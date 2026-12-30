// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The driver that joins Wave DOM changes to Sand style resolution.

use std::cell::Cell;
use std::sync::Arc;

use markup5ever::local_name;
use rustc_hash::{FxHashMap, FxHashSet};
use sand::animation_set::AnimationSet;
use sand::cascade::changes::{Reach, Restyled};
use sand::cascade::{resolve_env, DocumentStyles, ProbedPseudo};
use sand::computed::{StyleId, StylePool};
use sand::dom::{
    DefaultFontMetrics, ElementState as SandState, FontMetrics, FontRelativeMetrics, FontRequest,
    NodeId as SandNodeId,
};
use sand::limits::StyleLimits;
use sand::properties::property_meta;
use sand::selectors::invalidation::{Change as SandChange, DirtyMark};
use sand::selectors::{matches_selector_list, MatchContext, PseudoElement as SandPseudo, SelectorList};

use crate::linked_rules::SheetSource;
use crate::sand_dom::SandDom;
use crate::sand_sheets::rule_change::AppliedRuleChange;
use crate::sand_sheets::{SandSheets, SheetKey, SheetSpec, SheetTree};
use crate::{Document, NodeId as WaveNodeId, NodeKind, Viewport};

type FontMetricsHook = fn(FontRequest<'_>) -> FontRelativeMetrics;

thread_local! {
    static FONT_METRICS_HOOK: Cell<Option<FontMetricsHook>> = const { Cell::new(None) };
}

/// Installs the host font metrics source for Sand font-relative units.
pub fn set_sand_font_metrics_hook(hook: FontMetricsHook) {
    FONT_METRICS_HOOK.with(|cell| cell.set(Some(hook)));
}

#[derive(Clone, Copy, Default)]
struct SandFontMetrics;

impl FontMetrics for SandFontMetrics {
    fn relative_metrics(&self, font: FontRequest<'_>) -> FontRelativeMetrics {
        match FONT_METRICS_HOOK.with(|cell| cell.get()) {
            Some(hook) => hook(font),
            None => DefaultFontMetrics.relative_metrics(font),
        }
    }
}

/// Styles of one document, driven by incremental DOM marks.
pub struct SandStyles {
    styles: DocumentStyles,
    sheets: SandSheets,
    marks: Vec<(SandNodeId, Reach)>,
    released: Vec<(SandNodeId, usize)>,
    unstyled: FxHashSet<SandNodeId>,
    last_report: Vec<Restyled>,
    animations: AnimationSet,
    last_viewport: Option<Viewport>,
    last_media: Option<MediaState>,
    full: bool,
    refresh_animations: bool,
    styled_once: bool,
    built: bool,
    last_quirks: bool,
}

#[derive(Clone, Copy, PartialEq)]
struct MediaState {
    viewport: Viewport,
    print_media: bool,
    dark: bool,
    features: crate::MediaFeatures,
    scripting: bool,
    ua_sheets: usize,
}

fn media_state(doc: &Document) -> MediaState {
    MediaState {
        viewport: doc.viewport(),
        print_media: doc.is_print_media(),
        dark: doc.is_dark_color_scheme(),
        features: doc.media_features(),
        scripting: doc.scripting(),
        ua_sheets: doc
            .rare_doc
            .as_deref()
            .map_or(0, |rare| rare.ua_stylesheets.len()),
    }
}

impl SandStyles {
    /// A driver with no sheets yet; the first resolve reads the document's sheets.
    pub fn empty() -> Self {
        Self {
            styles: DocumentStyles::default(),
            sheets: SandSheets::new(),
            marks: Vec::new(),
            released: Vec::new(),
            unstyled: FxHashSet::default(),
            last_report: Vec::new(),
            animations: AnimationSet::default(),
            last_viewport: None,
            last_media: None,
            full: false,
            refresh_animations: false,
            styled_once: false,
            built: false,
            last_quirks: false,
        }
    }

    /// Builds the driver and its sheets from the document's current style elements.
    pub fn new(doc: &Document) -> Self {
        Self {
            sheets: Self::build_sheets(doc),
            last_viewport: Some(doc.viewport()),
            last_media: Some(media_state(doc)),
            built: true,
            last_quirks: doc.is_quirks_mode(),
            ..Self::empty()
        }
    }

    /// The driver's view of the pool and stored styles.
    pub fn document_styles(&self) -> &DocumentStyles {
        &self.styles
    }

    /// The driver's parsed sheets.
    pub fn sheets(&self) -> &SandSheets {
        &self.sheets
    }
    /// The driver's sheets for changes; marks the rule index stale.
    pub fn sheets_mut(&mut self) -> &mut SandSheets {
        self.sheets.note_changed();
        &mut self.sheets
    }

    /// The driver's animation set.
    pub fn animations(&self) -> &AnimationSet {
        &self.animations
    }

    /// The driver's animation set for changes.
    pub fn animations_mut(&mut self) -> &mut AnimationSet {
        &mut self.animations
    }

    /// The driver's view of the pool and stored styles for a new temporary style.
    pub fn document_styles_mut(&mut self) -> &mut DocumentStyles {
        &mut self.styles
    }

    fn add_ua_sheets(sheets: &mut SandSheets, doc: &Document) {
        let dom = SandDom::new(doc);
        sheets.set_quirks(doc.is_quirks_mode());
        sheets.add_ua_sheet(Arc::from(crate::ua_css::HTML_UA_CSS), &dom);
        if doc.scripting() {
            let css = format!(
                "@namespace url(http://www.w3.org/1999/xhtml);\n{}",
                crate::ua_css::SCRIPTING_UA_CSS
            );
            sheets.add_ua_sheet(Arc::from(css), &dom);
        }
        if doc.is_quirks_mode() {
            sheets.add_ua_sheet(Arc::from(crate::ua_css::QUIRKS_UA_CSS), &dom);
        }
        if let Some(rare) = doc.rare_doc.as_deref() {
            for css in &rare.ua_stylesheets {
                sheets.add_ua_sheet(css.clone(), &dom);
            }
        }
    }

    fn build_ua_sheets(doc: &Document) -> SandSheets {
        let mut sheets = SandSheets::new();
        Self::add_ua_sheets(&mut sheets, doc);
        sheets
    }

    fn build_sheets(doc: &Document) -> SandSheets {
        let dom = SandDom::new(doc);
        let mut sheets = Self::build_ua_sheets(doc);
        for entry in &doc.author_stylesheets {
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
                base: entry.base_url.as_ref().or(Some(doc.base_url())),
            };
            sheets.add_sheet(spec, &dom);
        }
        for (node, links) in doc.iter_nodes() {
            if links.kind != NodeKind::ShadowRoot {
                continue;
            }
            let Some(data) = doc.shadow_root_data(node) else {
                continue;
            };
            let Some(texts) = doc.shadow_sheet_entries.get(&node) else {
                continue;
            };
            for ((owner, sheet), text) in data.sheet_owners.iter().zip(texts) {
                let spec = SheetSpec {
                    css: text.css.clone(),
                    owner: (*owner).or(Some(node)),
                    tree: SheetTree::Shadow(data.host),
                    media: text.media.as_deref(),
                    media_conditions: &text.conditions.media,
                    layer: text.conditions.layer.as_deref(),
                    supports: text.conditions.supports.as_deref(),
                    import_parent: text.import_parent,
                    disabled: sheet.0.disabled(),
                    base: Some(doc.base_url()),
                };
                sheets.add_sheet(spec, &dom);
            }
        }
        sheets
    }

    /// Notes that the document's author sheets changed, to publish on the next resolve.
    pub fn note_sheets_changed(&mut self) {
        self.sheets.note_changed();
    }

    /// Marks one element alone or its whole subtree for the next resolve.
    pub fn mark(&mut self, node: WaveNodeId, reach: Reach) {
        self.marks.push((SandNodeId(node.index()), reach));
    }

    /// Notes a class change, with the names before and after it.
    pub fn note_class_change(
        &mut self,
        doc: &Document,
        node: WaveNodeId,
        before: Option<&str>,
        after: Option<&str>,
    ) {
        if let Some(name) = before {
            self.note_change(doc, node, SandChange::Class(name));
        }
        if let Some(name) = after {
            self.note_change(doc, node, SandChange::Class(name));
        }
    }

    /// Notes an id change, with the names before and after it.
    pub fn note_id_change(
        &mut self,
        doc: &Document,
        node: WaveNodeId,
        before: Option<&str>,
        after: Option<&str>,
    ) {
        if let Some(name) = before {
            self.note_change(doc, node, SandChange::Id(name));
        }
        if let Some(name) = after {
            self.note_change(doc, node, SandChange::Id(name));
        }
    }

    /// Notes an attribute change on `node`.
    pub fn note_attr_change(&mut self, doc: &Document, node: WaveNodeId, name: &str) {
        self.note_change(doc, node, SandChange::Attr(name));
        let reads = self
            .sheets
            .index()
            .decl_attr_names
            .iter()
            .any(|declared| declared.eq_ignore_ascii_case(name));
        if reads {
            self.mark(node, Reach::SelfOnly);
        }
    }

    /// Notes an element state change on `node`.
    pub fn note_state_change(&mut self, doc: &Document, node: WaveNodeId, states: SandState) {
        self.note_change(doc, node, SandChange::State(states));
    }

    /// Notes a text change in the child list of `parent`.
    pub fn note_text_change(&mut self, doc: &Document, parent: WaveNodeId) {
        self.note_change(doc, parent, SandChange::Text);
    }

    /// Notes any DOM change and records the marks Sand's feature set gives for it.
    pub fn note_change(&mut self, doc: &Document, node: WaveNodeId, change: SandChange<'_>) {
        let dom = SandDom::new(doc);
        let features = self.sheets.index().feature_set();
        let marks = &mut self.marks;
        features.for_each_dirty(&dom, SandNodeId(node.index()), change, &mut |id, dirty| {
            let reach = match dirty {
                DirtyMark::SelfOnly => Reach::SelfOnly,
                DirtyMark::Subtree => Reach::Subtree,
            };
            marks.push((id, reach));
        });
    }

    /// Notes a child inserted under `parent`; the parent subtree covers siblings.
    pub fn note_child_inserted(&mut self, doc: &Document, parent: WaveNodeId, child: WaveNodeId) {
        self.note_change(doc, parent, SandChange::Children);
        self.mark(child, Reach::Subtree);
    }

    /// Notes a child removed from `parent` and releases the removed node's styles.
    pub fn note_child_removed(&mut self, doc: &Document, parent: WaveNodeId, child: WaveNodeId) {
        self.note_change(doc, parent, SandChange::Children);
        self.release_node(child);
    }

    /// Notes a child moved between parents.
    pub fn note_move(
        &mut self,
        doc: &Document,
        old_parent: WaveNodeId,
        new_parent: WaveNodeId,
        child: WaveNodeId,
    ) {
        self.note_change(doc, old_parent, SandChange::Children);
        self.note_change(doc, new_parent, SandChange::Children);
        self.mark(child, Reach::Subtree);
    }

    /// Notes a new style element and returns its sheet handle.
    pub fn note_style_element(&mut self, doc: &Document, node: WaveNodeId) -> SheetKey {
        let dom = SandDom::new(doc);
        let css = Arc::from(doc.text_content(node).as_str());
        let spec = sheet_spec(doc, node, css);
        self.sheets.set_quirks(doc.is_quirks_mode());
        let animations = &self.animations;
        let (key, outcome) = self
            .sheets
            .add_local_sheet(spec, &dom, |name| animates(animations, name));
        self.apply_style_outcome(doc, node, &outcome);
        key
    }

    /// Notes a change to the text or media of a style element.
    pub fn note_style_changed(&mut self, doc: &Document, node: WaveNodeId) {
        let dom = SandDom::new(doc);
        let mut source = doc.sheet_source(node);
        source.media = source.media.filter(|text| !text.trim().is_empty());
        let animations = &self.animations;
        let Some(change) = self.sheets.rule_change(node, &source) else {
            self.sheets.remove_by_node(node);
            let css = Arc::from(source.css.as_ref());
            let spec = sheet_spec(doc, node, css);
            self.sheets.set_quirks(doc.is_quirks_mode());
            self.sheets.add_sheet(spec, &dom);
            self.full = true;
            return;
        };
        let outcome = self
            .sheets
            .apply_rule_change(change, &dom, |name| animates(animations, name));
        self.apply_style_outcome(doc, node, &outcome);
    }

    fn apply_style_outcome(
        &mut self,
        doc: &Document,
        node: WaveNodeId,
        outcome: &AppliedRuleChange,
    ) {
        if outcome.keyframes {
            self.refresh_animations = true;
        }
        if outcome.is_local && !outcome.page_wide && outcome.changed {
            self.mark_selector_matches(doc, node, &outcome.changed_selectors);
        }
    }

    fn mark_selector_matches(
        &mut self,
        doc: &Document,
        style: WaveNodeId,
        selectors: &[SelectorList],
    ) {
        if selectors.is_empty() {
            return;
        }
        let dom = SandDom::new(doc);
        let scope = doc.containing_shadow_root_id(style).unwrap_or(doc.root());
        let ctx = MatchContext {
            document_sheet: doc.shadow_root_data(scope).is_none(),
            ..MatchContext::default()
        };
        let mut stack = vec![scope];
        while let Some(parent) = stack.pop() {
            for node in doc.children(parent) {
                let sand = SandNodeId(node.index());
                if doc.element(node).is_some()
                    && selectors
                        .iter()
                        .any(|list| matches_selector_list(&dom, sand, list, &ctx))
                {
                    self.marks.push((sand, Reach::SelfOnly));
                }
                stack.push(node);
            }
        }
    }

    /// Notes that layout measured new sizes for these query containers.
    pub fn note_container_sizes_changed(&mut self, changed: &[WaveNodeId]) {
        for &node in changed {
            self.marks.push((SandNodeId(node.index()), Reach::Subtree));
        }
    }

    /// Restyles the marked elements at timeline time `now_ms`, in milliseconds.
    pub fn resolve(&mut self, doc: &Document, now_ms: f64) {
        let dom = SandDom::new(doc);
        let viewport = doc.viewport();
        let quirks = doc.is_quirks_mode();
        let state = media_state(doc);
        let mut rebuilt = false;
        if !self.built {
            self.sheets.set_quirks(quirks);
            Self::add_ua_sheets(&mut self.sheets, doc);
            self.sheets.reparse(&dom);
            self.built = true;
            self.last_quirks = quirks;
            self.last_viewport = Some(viewport);
            self.last_media = Some(state);
            rebuilt = true;
        }
        let ua_changed = quirks != self.last_quirks
            || self.last_media.is_some_and(|last| {
                last.scripting != state.scripting || last.ua_sheets != state.ua_sheets
            });
        if ua_changed {
            self.sheets.clear_ua_sheets();
            self.sheets.set_quirks(quirks);
            Self::add_ua_sheets(&mut self.sheets, doc);
            self.sheets.reparse(&dom);
            self.last_quirks = quirks;
            self.last_media = Some(state);
            self.full = true;
        }
        if rebuilt {
            self.full = true;
        }
        let resized = !rebuilt && self.last_viewport != Some(viewport);
        let media_changed = !rebuilt && self.last_media != Some(state);
        if media_changed {
            self.sheets.media_changed(&dom);
            self.last_media = Some(state);
        }
        if resized {
            self.last_viewport = Some(viewport);
        }
        let sheet_full = self.sheets.publish();
        if resized && self.styled_once {
            for node in crate::sand_media::invalidate_viewport_unit_styles(doc, &self.styles) {
                self.marks.push((SandNodeId(node.index()), Reach::SelfOnly));
            }
        }
        let full = !self.styled_once || sheet_full || self.full;
        let mut marked = self.take_marks();
        if full {
            marked.clear();
            if let Some(root) = doc.document_element() {
                marked.push((SandNodeId(root.index()), Reach::Subtree));
            }
        }
        let env = resolve_env(&dom, &SandFontMetrics);
        let limits = StyleLimits::default();
        self.last_report.clear();
        let mut report = Vec::new();
        let prev_len = self.styles.node_styles.len();
        let reused: Vec<SandNodeId> = self
            .unstyled
            .iter()
            .copied()
            .filter(|&id| {
                doc.element(WaveNodeId::from_index(id.as_usize() as u32).unwrap_or(doc.root()))
                    .is_some()
            })
            .collect();
        self.styles.restyle_marked(
            &dom,
            self.sheets.index(),
            &marked,
            env,
            &limits,
            &mut report,
        );
        for entry in report {
            let seen = self
                .last_report
                .iter_mut()
                .find(|seen| seen.node == entry.node && seen.pseudo == entry.pseudo);
            match seen {
                Some(seen) => seen.new = entry.new,
                None => self.last_report.push(entry),
            }
        }
        self.full = false;
        self.styled_once = true;
        let refresh = full || std::mem::take(&mut self.refresh_animations);
        self.update_animations(doc, now_ms, prev_len, refresh);
        for id in reused {
            self.unstyled.remove(&id);
        }
    }

    fn update_animations(&mut self, doc: &Document, now: f64, prev_len: usize, refresh: bool) {
        let styles = &self.styles;
        let pool = &styles.pool;
        let sheets = &self.sheets;
        let animations = &mut self.animations;
        let unstyled = &self.unstyled;
        let report = &self.last_report;
        let update_css = |animations: &mut AnimationSet,
                          key: (SandNodeId, Option<SandPseudo>),
                          values: &sand::computed::ExtStyle| {
            let scope =
                WaveNodeId::from_index(key.0.as_usize() as u32).unwrap_or_else(|| doc.root());
            animations.update_css_animations(
                key,
                values,
                pool,
                |name| sheets.keyframes_rule(doc, name, scope),
                now,
            );
        };
        for entry in &self.last_report {
            if entry.old == entry.new {
                continue;
            }
            let key = (entry.node, entry.pseudo);
            let values = pool.ext_style(pool.get(entry.new).ext);
            update_css(animations, key, values);
            let styled_before = entry.old != StyleId::INITIAL
                || (entry.node.as_usize() < prev_len && !unstyled.contains(&entry.node));
            if !styled_before {
                continue;
            }
            if crate::sand_damage::display_is_none(pool, entry.old) {
                continue;
            }
            if has_transition(pool, entry.new)
                && !was_rendered_before(doc, pool, styles, report, entry.node)
            {
                continue;
            }
            let Some(targets) = animations.transition_update(key, values, pool, now) else {
                continue;
            };
            let mut old_values = Vec::new();
            let mut new_values = Vec::new();
            for id in targets {
                let name = property_meta(id).name();
                let (Some(old_text), Some(new_text)) = (
                    serialize_property(pool, entry.old, name),
                    serialize_property(pool, entry.new, name),
                ) else {
                    continue;
                };
                old_values.push((id, old_text));
                new_values.push((id, new_text));
            }
            let old_refs: Vec<_> = old_values
                .iter()
                .map(|(id, value)| (*id, value.as_str()))
                .collect();
            let new_refs: Vec<_> = new_values
                .iter()
                .map(|(id, value)| (*id, value.as_str()))
                .collect();
            animations.update_transitions(key, &old_refs, &new_refs, values, pool, now);
        }
        if refresh {
            let mut keys = Vec::new();
            for (index, &style) in styles.node_styles.iter().enumerate() {
                if style != StyleId::INITIAL {
                    keys.push(((SandNodeId(index as u32), None), style));
                }
            }
            for (&(owner, pseudo), &style) in &styles.pseudo_styles {
                keys.push(((SandNodeId(owner), Some(pseudo)), style));
            }
            for (key, style) in keys {
                let values = pool.ext_style(pool.get(style).ext);
                update_css(animations, key, values);
            }
        }
        for key in animations
            .animations()
            .map(|(key, _)| key)
            .collect::<Vec<_>>()
        {
            let Some(style) = (match key.1 {
                None => Some(styles.style_for(key.0.as_usize())),
                Some(pseudo) => styles.pseudo_style_for(key.0.as_usize(), pseudo),
            }) else {
                continue;
            };
            let values = pool.ext_style(pool.get(style).ext);
            update_css(animations, key, values);
        }
    }

    /// The styles changed by the last resolve; old ids stay valid until the next one.
    pub fn take_restyled(&mut self) -> Vec<Restyled> {
        std::mem::take(&mut self.last_report)
    }

    pub fn style_of(&self, node: WaveNodeId) -> StyleId {
        self.styles.style_for(node.index() as usize)
    }

    /// The style of a pseudo-element, resolving a lazy one on demand.
    pub fn pseudo_style_of(
        &mut self,
        doc: &Document,
        node: WaveNodeId,
        pseudo: SandPseudo,
    ) -> Option<StyleId> {
        self.probe_pseudo_style(doc, node, pseudo)
            .map(|probed| probed.style)
    }

    /// The pseudo style of `node`, reading stored box pseudos and probing the rest on request.
    pub fn probe_pseudo_style(
        &mut self,
        doc: &Document,
        node: WaveNodeId,
        pseudo: SandPseudo,
    ) -> Option<ProbedPseudo> {
        if matches!(
            pseudo,
            SandPseudo::Before | SandPseudo::After | SandPseudo::Marker
        ) {
            let style = self
                .styles
                .pseudo_style_for(node.index() as usize, pseudo)?;
            return Some(ProbedPseudo {
                style,
                sets_background: false,
                sets_color: false,
            });
        }
        let dom = SandDom::new(doc);
        let env = resolve_env(&dom, &SandFontMetrics);
        let limits = StyleLimits::default();
        let index = self.sheets.index();
        self.styles
            .probe_pseudo(&dom, index, SandNodeId(node.index()), pseudo, env, &limits)
    }

    /// Whether any sheet in the index has a rule for `pseudo`.
    pub fn has_pseudo_rules(&self, pseudo: SandPseudo) -> bool {
        self.sheets.index().may_have_pseudo_rules(pseudo)
    }

    pub fn release_node(&mut self, node: WaveNodeId) {
        let id = SandNodeId(node.index());
        self.styles.release_node(node.index() as usize);
        self.animations.remove_node(id);
        self.unstyled.insert(id);
        self.released.push((id, self.marks.len()));
    }

    fn take_marks(&mut self) -> Vec<(SandNodeId, Reach)> {
        let marks = std::mem::take(&mut self.marks);
        let released = std::mem::take(&mut self.released);
        let mut latest: FxHashMap<SandNodeId, usize> = FxHashMap::default();
        for (id, at) in released {
            note(1);
            latest.insert(id, at);
        }
        let mut merged: FxHashMap<SandNodeId, Reach> = FxHashMap::default();
        for (index, (id, reach)) in marks.into_iter().enumerate() {
            note(1);
            if latest.get(&id).is_some_and(|&at| index < at) {
                continue;
            }
            let slot = merged.entry(id).or_insert(reach);
            if reach == Reach::Subtree {
                *slot = Reach::Subtree;
            }
        }
        merged.into_iter().collect()
    }

    /// The pending marks, for tests and callers that inspect the set.
    pub fn pending_marks(&self) -> &[(SandNodeId, Reach)] {
        &self.marks
    }

    /// Requests a full resolve on the next pass.
    pub fn request_full_restyle(&mut self) {
        self.full = true;
    }
}

fn sheet_spec<'a>(doc: &'a Document, node: WaveNodeId, css: Arc<str>) -> SheetSpec<'a> {
    let shadow = doc.containing_shadow_root_id(node);
    let tree = match shadow.and_then(|id| doc.shadow_root_data(id).map(|d| d.host)) {
        Some(host) => SheetTree::Shadow(host),
        None => SheetTree::Document,
    };
    let spec = SheetSpec {
        css,
        owner: Some(node),
        tree,
        media: media_attr(doc, node),
        media_conditions: &[],
        layer: None,
        supports: None,
        import_parent: None,
        disabled: false,
        base: Some(doc.base_url()),
    };
    spec
}

fn media_attr(doc: &Document, node: WaveNodeId) -> Option<&str> {
    doc.attr(node, &local_name!("media"))
        .filter(|text| !text.trim().is_empty())
}

/// Whether a running animation uses the keyframes named `name`.
fn animates(animations: &AnimationSet, name: &str) -> bool {
    animations.animations().any(|(_, a)| a.name == name)
}

fn serialize_property(pool: &StylePool, style: StyleId, name: &str) -> Option<String> {
    note(0);
    pool.serialize_property(style, name)
}

#[cfg(test)]
thread_local! {
    static COUNTERS: [Cell<usize>; 2] = const { [Cell::new(0), Cell::new(0)] };
}

fn note(_counter: usize) {
    #[cfg(test)]
    COUNTERS.with(|counts| counts[_counter].set(counts[_counter].get() + 1));
}

fn has_transition(pool: &StylePool, style: StyleId) -> bool {
    let ext = pool.ext_style(pool.get(style).ext);
    ext.0
        .iter()
        .any(|(id, _)| property_meta(*id).name().starts_with("transition"))
}

/// Whether `node` had rendered ancestors before this resolve, reading their old styles.
fn was_rendered_before(
    doc: &Document,
    pool: &StylePool,
    styles: &DocumentStyles,
    report: &[Restyled],
    node: SandNodeId,
) -> bool {
    let Some(generation) = doc.node_slot_generation(node.0) else {
        return true;
    };
    let Some(mut current) = WaveNodeId::from_parts(node.0, generation) else {
        return true;
    };
    while let Some(parent) = crate::flat_tree::flat_parent(doc, current) {
        if doc.element(parent).is_some() {
            let old = report
                .iter()
                .find(|entry| entry.pseudo.is_none() && entry.node == SandNodeId(parent.index()))
                .map_or_else(
                    || styles.style_for(parent.index() as usize),
                    |entry| entry.old,
                );
            if crate::sand_damage::display_is_none(pool, old) {
                return false;
            }
        }
        current = parent;
    }
    true
}

mod special_styles;

#[cfg(test)]
mod tests;
