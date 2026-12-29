// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Stylo 0.25 DOM bridge, single-threaded style resolution, and selector queries.

#![deny(unsafe_code)]

use std::cell::{Cell, RefCell, UnsafeCell};
use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::marker::PhantomData;
use std::mem::MaybeUninit;
use std::ptr::NonNull;
use std::sync::Arc;
use std::thread::LocalKey;

use markup5ever::{local_name, ns, LocalName as M5LocalName, Namespace as M5Namespace};
use rustc_hash::FxHashMap;
use selectors::attr::{
    AttrSelectorOperation, AttrSelectorOperator, CaseSensitivity, NamespaceConstraint,
    ParsedCaseSensitivity,
};
use selectors::bloom::BLOOM_HASH_MASK;
use selectors::context::SelectorCaches;
use selectors::matching::{ElementSelectorFlags, MatchingContext, VisitedHandlingMode};
use selectors::parser::Component;
use selectors::sink::Push;
use selectors::OpaqueElement;
use servo_arc::{Arc as ServoArc, ArcBorrow};
use smallvec::SmallVec;
use style::animation::{AnimationSetKey, AnimationState};
use style::applicable_declarations::ApplicableDeclarationBlock;
use style::bloom::{id_hash32, AtomExt};
use style::context::{
    RegisteredSpeculativePainter, RegisteredSpeculativePainters, SharedStyleContext,
    StackLimitChecker, StyleContext, ThreadLocalStyleContext,
};
use style::data::{ElementDataMut, ElementDataRef, ElementStyles};
use style::device::servo::FontMetricsProvider;
use style::dom::{
    FastSharingPrep, LayoutIterator, NodeInfo, OpaqueNode, TDocument, TElement, TNode, TShadowRoot,
};
use style::dom_apis::{
    element_closest, element_matches, query_selector as stylo_query_selector, MayUseInvalidation,
    QueryAll, QueryFirst, QuerySelectorAllResult, SelectorQuery,
};
use style::driver::traverse_dom;
use style::font_metrics::FontMetrics;
use style::global_style_data::GLOBAL_STYLE_DATA;
use style::invalidation::element::invalidation_map::TSStateForInvalidation;
use style::invalidation::element::invalidator::SiblingTraversalMap;
use style::invalidation::element::relative_selector::{
    DomMutationOperation, RelativeSelectorInvalidator,
};
use style::invalidation::element::restyle_hints::RestyleHint;
use style::parallel::{STACK_SAFETY_MARGIN_KB, STYLE_THREAD_STACK_SIZE_KB};
use style::properties::style_structs::Font;
use style::properties::{
    parse_style_attribute, CSSWideKeyword, ComputedValues, LonghandId, PropertyDeclarationBlock,
    PropertyDeclarationId,
};
use style::rule_tree::{CascadeLevel, CascadeOrigin, StyleSourceBorrow};
use style::sharing::{
    hash_sharing_key, CANDIDATE_HAS_PRES_HINTS, CANDIDATE_HAS_SHADOW_OR_SLOT,
    CANDIDATE_HAS_STYLE_ATTR, CANDIDATE_IS_LINK, CANDIDATE_MAY_MATCH_ID_RULES,
    REASONABLE_CLASS_LIST_SIZE,
};
use style::selector_parser::{NonTSPseudoClass, PseudoElement, SelectorParser, SnapshotMap};
use style::servo::restyle_damage::ServoRestyleDamage;
use style::shared_lock::{Locked, StylesheetGuards};
use style::stylesheets::layer_rule::LayerOrder;
use style::stylesheets::CssRuleType;
use style::stylist::RuleInclusion;
use style::thread_state::{self, ThreadState};
use style::traversal::{recalc_style_at, resolve_style, DomTraversal};
use style::traversal_flags::TraversalFlags;
use style::values::computed::font::{GenericFontFamily, SingleFontFamily};
use style::values::computed::{ContainerType, Content, CSSPixelLength, Image, Length};
use style::values::specified::font::QueryFontMetricsFlags;
use style::values::{AtomIdent, AtomString};
use style::Atom;
use stylo_dom::ElementState;

use crate::child_lists::LastIndex;
use crate::element::{
    ElementData, FormControlState, NamespaceId, EL_HAS_EXPORTPARTS, EL_HAS_PART, EL_HAS_PRES_HINTS,
    EL_HAS_STYLE_ATTR, EL_IS_LINK,
};
use crate::simple_query::{is_plain_ident, SimpleQuery};
use crate::text_buf::{bytes_eq, bytes_eq_ignore_ascii_case};
use crate::{establishes_fixed_cb, Damage, Document, NodeId, NodeKind, SelectorImpl, SelectorList};
use crate::{NODE_STYLE_DESCENDANT_DIRTY, NODE_STYLE_DIRTY};

static NS_ALL: [M5Namespace; 7] = [
    ns!(html),
    ns!(svg),
    ns!(mathml),
    ns!(xlink),
    ns!(xml),
    ns!(xmlns),
    ns!(),
];

thread_local! {
    static PART_COLLECTION_DEPTH: Cell<u32> = const { Cell::new(0) };
    static QUERY_TEMPLATE_CONTENTS: Cell<bool> = const { Cell::new(false) };
    static QUERY_LIGHT_TREE: Cell<bool> = const { Cell::new(false) };
    static AUTO_DIR_CACHE: RefCell<FxHashMap<NodeId, Option<&'static str>>> =
        RefCell::new(FxHashMap::default());
    static AUTO_DIR_STACK: Cell<Vec<AutoFrame>> = const { Cell::new(Vec::new()) };
    static AUTO_DIR_CACHING: Cell<bool> = const { Cell::new(false) };
    static RESTYLE_REPORT: RefCell<RestyleReport> = RefCell::new(RestyleReport::default());
    // Backing slices for `elements_with_id` during a selector query without heap allocation
    // in the common case; active only while `QueryIdScratchGuard` is live on the stack.
    static QUERY_ID_SCRATCH: QueryIdScratch = const { QueryIdScratch::new() };
}

/// Per-document style-pass scratch: parsed hint blocks and their cache.
pub(crate) struct StyleScratch {
    hint_blocks: RefCell<Vec<ServoArc<Locked<PropertyDeclarationBlock>>>>,
    hint_cache: RefCell<FxHashMap<Box<str>, (usize, bool)>>,
    active: Cell<bool>,
}

/// Shared handle to a document's style scratch, cloned by pass guards.
pub(crate) type StyleScratchRef = std::rc::Rc<StyleScratch>;

impl StyleScratch {
    /// Create empty scratch storage for a document.
    pub(crate) fn new() -> StyleScratchRef {
        std::rc::Rc::new(Self {
            hint_blocks: RefCell::new(Vec::new()),
            hint_cache: RefCell::new(FxHashMap::default()),
            active: Cell::new(false),
        })
    }

    fn is_active(&self) -> bool {
        self.active.get()
    }
}

/// Per-pass restyle outputs, cleared on entry and drop so a panic leaks no styles.
#[derive(Default)]
struct RestyleReport {
    layout_dirty: Vec<NodeId>,
    replaced_styles: Vec<(NodeId, ElementStyles)>,
    last_indexes: Vec<(NodeId, LastIndex)>,
    restyled_items: Vec<(NodeId, Option<ServoArc<ComputedValues>>)>,
    lang_cache: Option<(NodeId, Option<crate::text_buf::InternedStr>)>,
    layout_changed: bool,
    construct_changed: bool,
    first_styled: bool,
    /// Every element got its first style in this pass, and the lists hold none of them.
    all_new: bool,
    counters_changed: bool,
    paint_changed: bool,
    background_attachment_changed: bool,
}

impl RestyleReport {
    fn clear(&mut self) {
        self.layout_dirty.clear();
        self.replaced_styles.clear();
        self.last_indexes.clear();
        self.restyled_items.clear();
        self.lang_cache = None;
        self.layout_changed = false;
        self.construct_changed = false;
        self.first_styled = false;
        self.all_new = false;
        self.counters_changed = false;
        self.paint_changed = false;
        self.background_attachment_changed = false;
    }
}

/// Resets the per-pass restyle report on creation and drop, including on unwind.
struct RestyleReportGuard;

impl RestyleReportGuard {
    fn enter() -> Self {
        RESTYLE_REPORT.with(|report| report.borrow_mut().clear());
        Self
    }
}

impl Drop for RestyleReportGuard {
    fn drop(&mut self) {
        RESTYLE_REPORT.with(|report| report.borrow_mut().clear());
    }
}

const INLINE_ID_SCRATCH: usize = 16;
const MAX_SORTED_ID_MATCHES: usize = 32;

struct QueryIdScratch {
    inline: UnsafeCell<[MaybeUninit<WaveNode<'static>>; INLINE_ID_SCRATCH]>,
    used: Cell<usize>,
    overflow_len: Cell<usize>,
    overflow: RefCell<Vec<Box<[WaveNode<'static>]>>>,
    active: Cell<bool>,
}

impl QueryIdScratch {
    const fn new() -> Self {
        Self {
            inline: UnsafeCell::new([const { MaybeUninit::uninit() }; INLINE_ID_SCRATCH]),
            used: Cell::new(0),
            overflow_len: Cell::new(0),
            overflow: RefCell::new(Vec::new()),
            active: Cell::new(false),
        }
    }
}

#[cfg(test)]
thread_local! {
    pub(crate) static MARKER_PROBES: Cell<u32> = const { Cell::new(0) };
    static RESTYLE_COUNT: Cell<usize> = const { Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn reset_restyle_count() {
    RESTYLE_COUNT.with(|count| count.set(0));
}

#[cfg(test)]
pub(crate) fn restyle_count() -> usize {
    RESTYLE_COUNT.with(|count| count.get())
}

/// Sets a thread-local cell and restores its previous value on drop.
struct CellGuard<T: Copy + 'static> {
    cell: &'static LocalKey<Cell<T>>,
    previous: T,
    _not_send: PhantomData<*mut ()>,
}

impl<T: Copy + 'static> CellGuard<T> {
    fn enter(cell: &'static LocalKey<Cell<T>>, value: T) -> Self {
        Self::update(cell, |_| value)
    }

    fn update(cell: &'static LocalKey<Cell<T>>, update: impl FnOnce(T) -> T) -> Self {
        let previous = cell.get();
        cell.set(update(previous));
        Self {
            cell,
            previous,
            _not_send: PhantomData,
        }
    }

    fn restore(&mut self) {
        self.cell.set(self.previous);
    }
}

impl<T: Copy + 'static> Drop for CellGuard<T> {
    fn drop(&mut self) {
        self.restore();
    }
}

fn in_same_shadow_part_collection() -> bool {
    PART_COLLECTION_DEPTH.with(|depth| depth.get() > 0)
}

fn parse_exportparts(attr: &str) -> impl Iterator<Item = (&str, &str)> {
    attr.split(',').filter_map(|entry| {
        let entry = entry.trim();
        if entry.is_empty() {
            return None;
        }
        let mut parts = entry.split(':');
        let inner = parts.next()?.trim();
        if inner.is_empty() {
            return None;
        }
        let outer = match parts.next() {
            Some(value) => {
                let value = value.trim();
                if value.is_empty() {
                    return None;
                }
                value
            }
            None => inner,
        };
        if parts.next().is_some() {
            return None;
        }
        Some((inner, outer))
    })
}

thread_local! {
    static CURRENT_DOC: Cell<Option<NonNull<Document>>> = const { Cell::new(None) };
}

#[inline(always)]
fn current_doc_ptr() -> Option<NonNull<Document>> {
    CURRENT_DOC.with(Cell::get)
}

/// Document scope handed to a `with_doc` closure.
#[derive(Copy, Clone)]
pub struct DocScope<'doc>(PhantomData<&'doc Document>);

impl<'doc> DocScope<'doc> {
    /// Create a node handle bound to this scope's document.
    #[inline]
    pub fn node(self, id: NodeId) -> WaveNode<'doc> {
        handle(id)
    }
}

/// Restores the previous thread-local current document on drop.
struct DocRestore(Option<NonNull<Document>>);

impl Drop for DocRestore {
    fn drop(&mut self) {
        CURRENT_DOC.with(|cell| cell.set(self.0));
    }
}

/// Run `f` with `doc` bound as the current document.
pub fn with_doc<R>(doc: &Document, f: impl for<'doc> FnOnce(DocScope<'doc>) -> R) -> R {
    let ptr = NonNull::from(doc);
    let prev = CURRENT_DOC.with(|cell| cell.replace(Some(ptr)));
    let _restore = DocRestore(prev);
    assert!(
        prev.is_none() || prev == Some(ptr),
        "cannot nest with_doc for a different Document"
    );
    f(DocScope(PhantomData))
}

/// Stylo node handle. Stylo's sharing cache reinterprets candidates as holding a `usize` here, so
/// the handle must have the size and alignment of one; Stylo's own check misses a field reorder.
#[derive(Clone, Copy)]
#[cfg_attr(target_pointer_width = "64", repr(align(8)))]
pub struct WaveNode<'a> {
    id: NodeId,
    marker: PhantomData<&'a Document>,
}

const _: () = assert!(
    size_of::<WaveNode<'static>>() == size_of::<usize>()
        && align_of::<WaveNode<'static>>() == align_of::<usize>()
);

#[inline(always)]
fn handle<'a>(id: NodeId) -> WaveNode<'a> {
    WaveNode {
        id,
        marker: PhantomData,
    }
}

impl PartialEq for WaveNode<'_> {
    #[inline(always)]
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for WaveNode<'_> {}

impl Hash for WaveNode<'_> {
    #[inline(always)]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

impl fmt::Debug for WaveNode<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WaveNode")
            .field("id", &self.node_id())
            .finish()
    }
}

#[inline]
pub(crate) fn local_name_matches(doc: &Document, el: &ElementData, expected: &M5LocalName) -> bool {
    *doc.tag_name(el) == *expected || local_name_matches_slow(doc, el, expected)
}

// An HTML document folds the names of its foreign elements, but not of its HTML elements.
#[inline(never)]
fn local_name_matches_slow(doc: &Document, el: &ElementData, expected: &M5LocalName) -> bool {
    if doc.is_xml() || el.ns().is_html() {
        return false;
    }
    let stored: &str = doc.tag_name(el);
    let expected: &str = expected;
    bytes_eq_ignore_ascii_case(stored.as_bytes(), expected.as_bytes())
}

#[inline(always)]
fn attr_local_matches_fold(stored: &M5LocalName, expected: &M5LocalName, fold: bool) -> bool {
    stored == expected || (fold && attr_name_fold_slow(stored, expected))
}

#[inline(never)]
fn attr_name_fold_slow(stored: &M5LocalName, expected: &M5LocalName) -> bool {
    let stored: &str = stored;
    let expected: &str = expected;
    bytes_eq_ignore_ascii_case(stored.as_bytes(), expected.as_bytes())
}

#[inline(never)]
fn has_class_fold_slow(classes: &[AtomIdent], search_name: &AtomIdent) -> bool {
    classes.iter().any(|class| {
        class == search_name
            || bytes_eq_ignore_ascii_case(class.0.as_bytes(), search_name.0.as_bytes())
    })
}

#[inline(never)]
fn has_id_fold_slow(el_id: &str, expected: &str) -> bool {
    bytes_eq_ignore_ascii_case(el_id.as_bytes(), expected.as_bytes())
}

#[inline(never)]
fn attr_value_matches_slow(
    doc: &Document,
    value: crate::text_buf::InternedStr,
    operation: &AttrSelectorOperation<&AtomString>,
) -> bool {
    operation.eval_str(doc.strings.get(value))
}

fn has_fixed_background_attachment(style: &ComputedValues) -> bool {
    use style::properties::generated::longhands::background_attachment::single_value::computed_value::T as Attachment;
    style
        .get_background()
        .background_attachment
        .0
        .contains(&Attachment::Fixed)
}

fn generated_styles(styles: &ElementStyles) -> [Option<&ServoArc<ComputedValues>>; 3] {
    crate::BOX_PSEUDOS.map(|pseudo| styles.pseudos.get(&pseudo))
}

/// Whether a reader of `replaced_styles` can see a difference between the old and new styles.
fn replaced_styles_differ(old: &ElementStyles, new: &ElementStyles, has_parts: bool) -> bool {
    let (old_primary, new_primary) = match (old.get_primary(), new.get_primary()) {
        (None, None) => return false,
        (Some(old), Some(new)) => (old, new),
        _ => return true,
    };
    if ServoArc::ptr_eq(old_primary, new_primary) {
        return !same_pseudo_styles(old, new);
    }
    has_parts
        || !same_style_structs(old_primary, new_primary)
        || old_primary.effective_zoom != new_primary.effective_zoom
        || old_primary.custom_properties() != new_primary.custom_properties()
        || !same_pseudo_styles(old, new)
        || names_image(new_primary)
}

/// Whether a style names an image. A new style asks again for one that failed, even an equal one.
fn names_image(style: &ComputedValues) -> bool {
    let is_url = |image: &Image| matches!(image, Image::Url(_));
    style.get_background().background_image.0.iter().any(is_url)
        || style.get_svg().mask_image.0.iter().any(is_url)
        || is_url(&style.get_border().border_image_source)
        || is_url(&style.get_list().list_style_image)
        || matches!(style.get_content(), Content::Items(_))
}

macro_rules! same_style_structs {
    ($($getter:ident),* $(,)?) => {
        fn same_style_structs(old: &ComputedValues, new: &ComputedValues) -> bool {
            $(
                if !std::ptr::eq(old.$getter(), new.$getter())
                    && old.$getter() != new.$getter()
                {
                    return false;
                }
            )*
            true
        }
    };
}

same_style_structs!(
    get_background,
    get_border,
    get_box,
    get_column,
    get_counters,
    get_effects,
    get_font,
    get_inherited_box,
    get_inherited_svg,
    get_inherited_table,
    get_inherited_text,
    get_inherited_ui,
    get_list,
    get_margin,
    get_outline,
    get_padding,
    get_page,
    get_position,
    get_svg,
    get_table,
    get_text,
    get_ui,
    get_xul,
);

fn same_pseudo_styles(old: &ElementStyles, new: &ElementStyles) -> bool {
    old.pseudos
        .as_array()
        .iter()
        .zip(new.pseudos.as_array())
        .all(|(old, new)| match (old, new) {
            (Some(old), Some(new)) => ServoArc::ptr_eq(old, new),
            (old, new) => old.is_none() && new.is_none(),
        })
}

/// Whether the element or one of its pseudo-elements has a fixed background, any of which
/// stays put while the page scrolls.
fn paints_fixed_background(styles: &ElementStyles) -> bool {
    let primary = styles.get_primary();
    primary
        .into_iter()
        .chain(generated_styles(styles).into_iter().flatten())
        .any(|style| has_fixed_background_attachment(style))
}

/// Whether an overflow-class restyle changed state that fragments store: their transform or
/// their stacking context. Text decorations share that damage class but are read at paint time.
fn fragment_state_changed(old: &ComputedValues, new: &ComputedValues) -> bool {
    let old_box = old.get_box();
    let new_box = new.get_box();
    old_box.transform != new_box.transform
        || old_box.translate != new_box.translate
        || old_box.scale != new_box.scale
        || old_box.rotate != new_box.rotate
        || old_box.transform_origin != new_box.transform_origin
        || old_box.transform_style != new_box.transform_style
        || old_box.perspective != new_box.perspective
        || old_box.perspective_origin != new_box.perspective_origin
        || old.get_position().z_index != new.get_position().z_index
        || old.guarantees_stacking_context() != new.guarantees_stacking_context()
}

fn lang_tag_matches(lang: &str, arg: &str) -> bool {
    let arg = arg.trim();
    if arg.is_empty() {
        return false;
    }
    let lang = lang.trim();
    if arg == "*" {
        return !lang.is_empty();
    }
    let (l, a) = (lang.as_bytes(), arg.as_bytes());
    bytes_eq_ignore_ascii_case(l, a)
        || (l.len() > a.len() && l[a.len()] == b'-' && bytes_eq_ignore_ascii_case(&l[..a.len()], a))
}

impl<'a> WaveNode<'a> {
    /// Create a node handle for `id`.
    #[inline]
    pub(crate) fn new(id: NodeId) -> Self {
        handle(id)
    }

    #[inline(always)]
    #[allow(unsafe_code)]
    fn doc(&self) -> &'a Document {
        let ptr = current_doc_ptr().expect("WaveNode used outside with_doc");
        // SAFETY: `with_doc` binds CURRENT_DOC to the document for the whole call and
        // rejects nesting another document; `DocScope` branding keeps handles inside it.
        unsafe { ptr.as_ref() }
    }

    /// Return this handle's node identifier.
    #[inline(always)]
    pub fn node_id(&self) -> NodeId {
        self.id
    }

    #[inline(always)]
    fn element(&self) -> Option<&'a ElementData> {
        self.doc().element(self.node_id())
    }

    #[inline(always)]
    fn stylo_data(&self) -> Option<&'a style::data::ElementDataWrapper> {
        self.doc().stylo_data(self.node_id())
    }

    fn or_selector_flags(&self, flags: ElementSelectorFlags) {
        let doc = self.doc();
        let Some(links) = doc.links(self.node_id()) else {
            return;
        };
        match links.kind {
            NodeKind::Element => {
                if let Some(el) = doc.elements.get(links.payload_idx()) {
                    el.or_selector_flags(flags);
                }
            }
            NodeKind::ShadowRoot => {
                if let Some(data) = doc.shadows.get(links.payload_idx()) {
                    data.selector_flags.set(data.selector_flags.get() | flags);
                }
            }
            NodeKind::Document => doc.or_document_selector_flags(flags),
            _ => {}
        }
    }

    pub(crate) fn mark_ancestors_dirty(&self) {
        let doc = self.doc();
        let mut current = crate::flat_tree::flat_parent(doc, self.node_id());
        while let Some(id) = current {
            let Some(links) = doc.links(id) else {
                break;
            };
            if links.flags() & NODE_STYLE_DESCENDANT_DIRTY != 0 {
                break;
            }
            doc.flag_style_dirty_descendants(id);
            current = crate::flat_tree::flat_parent(doc, id);
        }
    }

    #[inline(always)]
    fn links(&self) -> Option<&'a crate::TreeLinks> {
        self.doc().links(self.node_id())
    }

    #[inline(always)]
    fn kind(&self) -> Option<NodeKind> {
        self.links().map(|links| links.kind)
    }

    #[inline(always)]
    fn node(&self, id: NodeId) -> Self {
        handle(id)
    }

    fn link(&self, pick: fn(&crate::TreeLinks) -> Option<NodeId>) -> Option<Self> {
        pick(self.links()?).map(|id| self.node(id))
    }

    fn element_lang(&self) -> Option<&'a str> {
        let doc = self.doc();
        if doc.stylo_scratch.is_active() {
            let cached = RESTYLE_REPORT.with(|report| report.borrow().lang_cache);
            if let Some((id, cached)) = cached {
                if id == self.id {
                    return cached.map(|value| doc.strings.get(value));
                }
            }
        }
        let found = element_lang_interned(doc, self.id);
        if doc.stylo_scratch.is_active() {
            RESTYLE_REPORT.with(|report| report.borrow_mut().lang_cache = Some((self.id, found)));
        }
        found.map(|value| doc.strings.get(value))
    }

    fn matches_lang(&self, arg: &str) -> bool {
        self.element_lang()
            .is_some_and(|lang| lang_tag_matches(lang, arg))
    }

    fn matches_dir(&self, dir: &str) -> bool {
        let target = dir.trim();
        if !(target.eq_ignore_ascii_case("ltr") || target.eq_ignore_ascii_case("rtl")) {
            return false;
        }
        element_directionality(self.doc(), self.node_id()).eq_ignore_ascii_case(target)
    }

    fn hint_css(&self) -> Option<String> {
        let doc = self.doc();
        crate::presentational_hints::hint_css(doc, self.id, doc.element(self.id)?)
    }

    #[inline]
    fn may_have_presentational_hints_for(&self, doc: &Document, el: &ElementData) -> bool {
        if !el.ns().is_html() {
            return el.ns().is_svg() && el.flags & EL_HAS_PRES_HINTS != 0;
        }
        if el.flags & EL_HAS_PRES_HINTS != 0 {
            return true;
        }
        if *doc.tag_name(el) == local_name!("bdi") {
            return true;
        }
        if *doc.tag_name(el) == local_name!("input") {
            return is_telephone_input(doc, el);
        }
        if *doc.tag_name(el) == local_name!("td") || *doc.tag_name(el) == local_name!("th") {
            return crate::presentational_hints::table_cellpadding_for(doc, self.id).is_some();
        }
        false
    }

    #[inline]
    fn sharing_flags(&self, doc: &Document, el: &ElementData, shared: &SharedStyleContext) -> u16 {
        let mut flags = 0u16;
        if el.flags & EL_IS_LINK != 0 {
            flags |= CANDIDATE_IS_LINK;
        }
        if el.inline_style().is_some() {
            flags |= CANDIDATE_HAS_STYLE_ATTR;
        }
        if self.may_have_presentational_hints_for(doc, el) {
            flags |= CANDIDATE_HAS_PRES_HINTS;
        }
        if let Some(id) = el.id_str(&doc.attr_pool, &doc.strings) {
            if shared.stylist.may_have_rules_for_id_str(id, *self) {
                flags |= CANDIDATE_MAY_MATCH_ID_RULES;
            }
        }
        if (doc.has_shadow_roots() || !doc.assigned_slot.is_empty())
            && (self.containing_shadow().is_some()
                || el.shadow_root().is_some()
                || (!doc.assigned_slot.is_empty() && doc.assigned_slot.contains_key(&self.id)))
        {
            flags |= CANDIDATE_HAS_SHADOW_OR_SLOT;
        }
        flags
    }

    #[inline]
    fn sharing_key_and_flags_from(
        &self,
        doc: &Document,
        el: &ElementData,
        parent_ptr: usize,
        shared: &SharedStyleContext,
    ) -> (u32, u16) {
        let fast_key = hash_sharing_key(
            parent_ptr,
            doc.tag_name(el).get_hash() as u32,
            element_namespace(el).get_hash() as u32,
            el.state().bits(),
            el.flags & EL_IS_LINK != 0,
            el.classes(&doc.attr_pool),
        );
        (fast_key, self.sharing_flags(doc, el, shared))
    }
}

fn element_lang_interned(doc: &Document, start: NodeId) -> Option<crate::text_buf::InternedStr> {
    let lang_name = local_name!("lang");
    let mut cur = Some(start);
    let own_lang = |el: &ElementData| {
        let accepts = matches!(
            el.ns(),
            NamespaceId::Html | NamespaceId::Svg | NamespaceId::MathMl
        );
        let mut plain = None;
        let pool = doc.attr_pool();
        for attr in el.attrs(pool) {
            if pool.names.name(attr.name) != &lang_name {
                continue;
            }
            if attr.name.ns() == NamespaceId::Xml {
                return Some(attr.value);
            }
            if attr.name.ns() == NamespaceId::None && accepts {
                plain = Some(attr.value);
            }
        }
        plain
    };
    while let Some(id) = cur {
        let Some(links) = doc.links(id) else {
            break;
        };
        if links.kind == NodeKind::Element {
            let own = doc.element(id).and_then(own_lang);
            if own.is_some() {
                return own;
            }
        }
        cur = parent_or_host_element(doc, id);
    }
    None
}

/// The element `dir` and `lang` inherit from: HTML follows the light tree and steps from a shadow
/// root to its host, so the slot an element is assigned to never contributes.
fn parent_or_host_element(doc: &Document, node: NodeId) -> Option<NodeId> {
    let parent = doc.links(node)?.parent?;
    match doc.links(parent)?.kind {
        NodeKind::ShadowRoot => doc.shadow_root_data(parent).map(|data| data.host),
        NodeKind::Element => Some(parent),
        _ => None,
    }
}

fn strong_char_dir(ch: char) -> Option<&'static str> {
    let code = ch as u32;
    if code == 0x200E {
        return Some("ltr");
    }
    if matches!(code, 0x061C | 0x200F) {
        return Some("rtl");
    }
    let rtl = matches!(
        code,
        0x0590..=0x08FF
            | 0xFB1D..=0xFDFF
            | 0xFE70..=0xFEFF
            | 0x10800..=0x10FFF
            | 0x1E800..=0x1EFFF
    );
    if rtl && ch.is_alphabetic() {
        return Some("rtl");
    }
    ch.is_alphabetic().then_some("ltr")
}

const AUTO_FRAME_LIGHT: u8 = 0;
const AUTO_FRAME_ASSIGNED: u8 = 1;

#[derive(Clone, Copy)]
struct AutoFrame {
    node: NodeId,
    next_child: Option<NodeId>,
    assigned_index: usize,
    mode: u8,
}

enum AutoCacheLookup {
    Miss,
    None,
    Some(&'static str),
}

struct AutoDirCacheGuard {
    caching: CellGuard<bool>,
}

impl AutoDirCacheGuard {
    fn enter() -> Self {
        AUTO_DIR_CACHE.with(|cache| cache.borrow_mut().clear());
        Self {
            caching: CellGuard::enter(&AUTO_DIR_CACHING, true),
        }
    }
}

impl Drop for AutoDirCacheGuard {
    fn drop(&mut self) {
        self.caching.restore();
        AUTO_DIR_CACHE.with(|cache| cache.borrow_mut().clear());
    }
}

fn should_skip_auto_descendant(doc: &Document, node: NodeId) -> bool {
    let Some(el) = doc.element(node) else {
        return false;
    };
    if !el.ns().is_html() {
        return false;
    }
    if dir_state(doc, node).is_some() {
        return true;
    }
    let name: &str = doc.tag_name(el);
    ["bdi", "script", "style", "textarea"]
        .iter()
        .any(|tag| name.eq_ignore_ascii_case(tag))
}

fn init_auto_frame(doc: &Document, node: NodeId) -> AutoFrame {
    if doc.has_shadow_roots() {
        let is_slot = doc.html_tag(node) == Some(&local_name!("slot"));
        if is_slot
            && doc
                .slot_assignments
                .get(&node)
                .is_some_and(|nodes| !nodes.is_empty())
        {
            return AutoFrame {
                node,
                next_child: None,
                assigned_index: 0,
                mode: AUTO_FRAME_ASSIGNED,
            };
        }
    }
    AutoFrame {
        node,
        next_child: doc.links(node).and_then(|links| links.first_child()),
        assigned_index: 0,
        mode: AUTO_FRAME_LIGHT,
    }
}

fn next_auto_child(doc: &Document, frame: &mut AutoFrame) -> Option<(NodeId, bool)> {
    if frame.mode == AUTO_FRAME_ASSIGNED {
        let nodes = doc.slot_assignments.get(&frame.node)?;
        let id = *nodes.get(frame.assigned_index)?;
        frame.assigned_index += 1;
        return Some((id, true));
    }
    let id = frame.next_child?;
    frame.next_child = doc.links(id).and_then(|links| links.next_sibling);
    Some((id, false))
}

fn lookup_auto_dir_cache(node: NodeId) -> AutoCacheLookup {
    AUTO_DIR_CACHE.with(|cache| match cache.borrow().get(&node) {
        None => AutoCacheLookup::Miss,
        Some(None) => AutoCacheLookup::None,
        Some(Some(dir)) => AutoCacheLookup::Some(dir),
    })
}

fn cache_auto_dir_ancestors(stack: &[AutoFrame], dir: &'static str) {
    AUTO_DIR_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        for frame in stack {
            cache.insert(frame.node, Some(dir));
        }
    });
}

fn cache_auto_dir_if(caching: bool, stack: &[AutoFrame], dir: &'static str) {
    if caching {
        cache_auto_dir_ancestors(stack, dir);
    }
}

fn visit_auto_child(
    doc: &Document,
    child: NodeId,
    caching: bool,
    stack: &mut Vec<AutoFrame>,
) -> Option<Option<&'static str>> {
    if caching {
        match lookup_auto_dir_cache(child) {
            AutoCacheLookup::Some(dir) => return Some(Some(dir)),
            AutoCacheLookup::None => return Some(None),
            AutoCacheLookup::Miss => {}
        }
    }
    stack.push(init_auto_frame(doc, child));
    None
}

fn input_auto_direction_associated(raw: Option<&str>) -> bool {
    let Some(value) = raw else {
        return true;
    };
    let value = value.trim();
    const EXCLUDED: &[&str] = &[
        "date",
        "month",
        "week",
        "time",
        "datetime-local",
        "number",
        "range",
        "color",
        "checkbox",
        "radio",
        "file",
        "image",
    ];
    !EXCLUDED.iter().any(|kind| value.eq_ignore_ascii_case(kind))
}

fn compute_input_auto_direction(doc: &Document, node: NodeId) -> Option<Option<&'static str>> {
    let el = doc.element(node)?;
    if !el.ns().is_html() {
        return None;
    }
    let name: &str = doc.tag_name(el);
    if name == "input" {
        let input_type = doc.attr(node, &local_name!("type"));
        if !input_auto_direction_associated(input_type) {
            return Some(Some("ltr"));
        }
        let dir = match doc.form_control_state(node) {
            Some(FormControlState::TextInput {
                value,
                value_dirty: true,
                ..
            }) => value.chars().find_map(strong_char_dir),
            _ => doc
                .attr(node, &local_name!("value"))
                .and_then(|value| value.chars().find_map(strong_char_dir)),
        };
        return Some(Some(dir.unwrap_or("ltr")));
    }
    if name == "textarea" {
        let live = match doc.form_control_state(node) {
            Some(FormControlState::TextArea {
                value,
                value_dirty: true,
                ..
            }) => Some(value.as_str()),
            _ => None,
        };
        let dir = match live {
            Some(value) => value.chars().find_map(strong_char_dir),
            None => crate::flat_tree::text_content(doc, node)
                .chars()
                .find_map(strong_char_dir),
        };
        return Some(Some(dir.unwrap_or("ltr")));
    }
    None
}

/// A defined state of `dir`. Enumerated attributes match without trimming, so any other value,
/// padded keywords included, behaves as if the attribute were missing.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DirState {
    Ltr,
    Rtl,
    Auto,
}

pub(crate) fn dir_state(doc: &Document, node: NodeId) -> Option<DirState> {
    let value = doc.attr(node, &local_name!("dir"))?;
    if value.eq_ignore_ascii_case("ltr") {
        Some(DirState::Ltr)
    } else if value.eq_ignore_ascii_case("rtl") {
        Some(DirState::Rtl)
    } else if value.eq_ignore_ascii_case("auto") {
        Some(DirState::Auto)
    } else {
        None
    }
}

fn is_telephone_input(doc: &Document, el: &ElementData) -> bool {
    el.ns().is_html()
        && &**doc.tag_name(el) == "input"
        && crate::input_type_matches(
            el.attr(&doc.attr_pool, &doc.strings, &local_name!("type")),
            "tel",
        )
}

/// Controls whose parts have no stored style that could tell what changed.
fn has_control_parts(doc: &Document, node: NodeId) -> bool {
    matches!(doc.html_tag(node), Some(tag) if matches!(&**tag, "select" | "input"))
}

pub(crate) fn own_dir(doc: &Document, id: NodeId) -> Option<&'static str> {
    let el = doc.element(id)?;
    if !el.ns().is_html() {
        return None;
    }
    let auto = match dir_state(doc, id) {
        Some(DirState::Ltr) => return Some("ltr"),
        Some(DirState::Rtl) => return Some("rtl"),
        Some(DirState::Auto) => true,
        None if is_telephone_input(doc, el) => return Some("ltr"),
        None => &**doc.tag_name(el) == "bdi",
    };
    auto.then(|| auto_direction(doc, id).unwrap_or("ltr"))
}

fn element_directionality(doc: &Document, node: NodeId) -> &'static str {
    let mut cur = Some(node);
    while let Some(id) = cur {
        if let Some(dir) = own_dir(doc, id) {
            return dir;
        }
        cur = parent_or_host_element(doc, id);
    }
    "ltr"
}

fn slot_host_direction(doc: &Document, node: NodeId) -> Option<&'static str> {
    let el = doc.element(node)?;
    if !(el.ns().is_html() && &**doc.tag_name(el) == "slot") {
        return None;
    }
    let shadow = crate::flat_tree::containing_shadow_root(doc, node)?;
    let host = doc.shadow_root_data(shadow)?.host;
    Some(element_directionality(doc, host))
}

fn compute_auto_direction(doc: &Document, root: NodeId, caching: bool) -> Option<&'static str> {
    if let Some(dir) = compute_input_auto_direction(doc, root) {
        return dir;
    }
    AUTO_DIR_STACK.with(|stack_cell| {
        // Taken, not borrowed: a slot resolves its host's direction, and an auto host starts a
        // nested scan that needs the scratch stack while this one is still running.
        let mut stack = stack_cell.take();
        stack.push(init_auto_frame(doc, root));
        let result = loop {
            let next = {
                let Some(frame) = stack.last_mut() else {
                    break None;
                };
                next_auto_child(doc, frame)
            };
            let Some((child, from_assigned)) = next else {
                let Some(frame) = stack.pop() else {
                    break None;
                };
                if caching {
                    AUTO_DIR_CACHE.with(|cache| {
                        cache.borrow_mut().insert(frame.node, None);
                    });
                }
                continue;
            };
            match doc.links(child).map(|links| links.kind) {
                Some(NodeKind::Text) => {
                    if let Some(dir) = doc
                        .text(child)
                        .and_then(|text| text.chars().find_map(strong_char_dir))
                    {
                        if caching {
                            cache_auto_dir_ancestors(&stack, dir);
                        }
                        break Some(dir);
                    }
                }
                Some(NodeKind::Element) => {
                    if should_skip_auto_descendant(doc, child) {
                        continue;
                    }
                    if !from_assigned {
                        if let Some(dir) = slot_host_direction(doc, child) {
                            cache_auto_dir_if(caching, &stack, dir);
                            break Some(dir);
                        }
                    }
                    if let Some(hit) = visit_auto_child(doc, child, caching, &mut stack) {
                        if let Some(dir) = hit {
                            cache_auto_dir_ancestors(&stack, dir);
                            break Some(dir);
                        }
                        continue;
                    }
                }
                Some(NodeKind::ShadowRoot) | Some(NodeKind::Document) => {
                    if let Some(hit) = visit_auto_child(doc, child, caching, &mut stack) {
                        if let Some(dir) = hit {
                            cache_auto_dir_ancestors(&stack, dir);
                            break Some(dir);
                        }
                        continue;
                    }
                }
                _ => {}
            }
        };
        stack.clear();
        stack_cell.set(stack);
        result
    })
}

fn auto_direction(doc: &Document, node: NodeId) -> Option<&'static str> {
    let caching = AUTO_DIR_CACHING.with(|caching| caching.get());
    if caching {
        match lookup_auto_dir_cache(node) {
            AutoCacheLookup::Some(dir) => return Some(dir),
            AutoCacheLookup::None => return None,
            AutoCacheLookup::Miss => {}
        }
    }
    let result = compute_auto_direction(doc, node, caching);
    if caching {
        AUTO_DIR_CACHE.with(|cache| {
            cache.borrow_mut().insert(node, result);
        });
    }
    result
}

#[inline(always)]
fn attr_value_matches(
    doc: &Document,
    value: crate::text_buf::InternedStr,
    operation: &AttrSelectorOperation<&AtomString>,
) -> bool {
    match operation {
        AttrSelectorOperation::Exists => true,
        AttrSelectorOperation::WithValue {
            operator: AttrSelectorOperator::Equal,
            case_sensitivity: CaseSensitivity::CaseSensitive,
            value: expected,
        } => {
            let expected: &str = expected.as_ref();
            bytes_eq(doc.strings.get(value).as_bytes(), expected.as_bytes())
        }
        _ => attr_value_matches_slow(doc, value, operation),
    }
}

#[inline]
fn namespace_atom(ns: NamespaceId) -> &'static M5Namespace {
    match ns {
        NamespaceId::Html => &NS_ALL[0],
        NamespaceId::Svg => &NS_ALL[1],
        NamespaceId::MathMl => &NS_ALL[2],
        NamespaceId::XLink => &NS_ALL[3],
        NamespaceId::Xml => &NS_ALL[4],
        NamespaceId::Xmlns => &NS_ALL[5],
        NamespaceId::None | NamespaceId::Custom => &NS_ALL[6],
    }
}

#[inline]
fn element_namespace(el: &ElementData) -> &M5Namespace {
    if el.ns() == NamespaceId::Custom {
        if let Some(ns) = el.custom_namespace() {
            return ns;
        }
    }
    namespace_atom(el.ns())
}

/// Clears the hint block cache around a style pass; only `&mut Document` may clear blocks.
struct HintCacheGuard(StyleScratchRef);

impl HintCacheGuard {
    fn enter(doc: &mut Document) -> Self {
        let scratch = doc.stylo_scratch.clone();
        scratch.hint_blocks.borrow_mut().clear();
        scratch.hint_cache.borrow_mut().clear();
        scratch.active.set(true);
        Self(scratch)
    }
}

impl Drop for HintCacheGuard {
    fn drop(&mut self) {
        self.0.active.set(false);
        self.0.hint_cache.borrow_mut().clear();
    }
}

/// Parse a style attribute or hint sheet once per pass; equal texts share one block.
fn cached_style_block(
    doc: &Document,
    css: &str,
) -> (ServoArc<Locked<PropertyDeclarationBlock>>, bool) {
    let scratch = &doc.stylo_scratch;
    if let Some((index, empty)) = scratch.hint_cache.borrow().get(css).copied() {
        if let Some(arc) = scratch.hint_blocks.borrow().get(index).cloned() {
            return (arc, empty);
        }
    }
    let block = parse_style_attribute(
        css,
        &doc.url_extra_data,
        None,
        doc.quirks_mode(),
        CssRuleType::Style,
    );
    let empty = block.is_empty();
    let arc = ServoArc::new(doc.shared_lock.wrap(block));
    let index = {
        let mut blocks = scratch.hint_blocks.borrow_mut();
        let index = blocks.len();
        blocks.push(arc.clone());
        index
    };
    scratch
        .hint_cache
        .borrow_mut()
        .insert(Box::from(css), (index, empty));
    (arc, empty)
}

#[allow(unsafe_code)]
fn push_hint_block<'a, V>(doc: &'a Document, css: &str, hints: &mut V)
where
    V: Push<ApplicableDeclarationBlock<'a>>,
{
    let (arc, empty) = cached_style_block(doc, css);
    if empty {
        return;
    }
    let ptr: *const Locked<PropertyDeclarationBlock> = &*arc;
    // SAFETY: hint_blocks owns an Arc clone and is cleared only under &mut Document,
    // so no borrow tied to `&'a Document` can be live when the block is dropped.
    let borrow: ArcBorrow<'a, _> = unsafe { ArcBorrow::from_ref(&*ptr) };
    hints.push(ApplicableDeclarationBlock::from_declarations(
        StyleSourceBorrow::from_declarations(borrow),
        CascadeLevel::new(CascadeOrigin::PresHints),
        LayerOrder::root(),
    ));
}

#[rustfmt::skip]
impl<'a> NodeInfo for WaveNode<'a> {
    fn is_element(&self) -> bool { self.kind() == Some(NodeKind::Element) }
    fn is_text_node(&self) -> bool { self.kind() == Some(NodeKind::Text) }
}

// Light document-tree membership only: shadow roots, shadow descendants, template contents
// and detached nodes are excluded so selector ID fast paths stay within one tree scope.
fn is_in_document_tree(doc: &Document, node: NodeId) -> bool {
    let root = doc.root();
    let template_owners = doc
        .rare_doc
        .as_deref()
        .map(|rare| &rare.template_owners)
        .filter(|owners| !owners.is_empty());
    let mut current = Some(node);
    while let Some(id) = current {
        if id == root {
            return true;
        }
        let Some(links) = doc.links(id) else {
            return false;
        };
        if matches!(links.kind, NodeKind::ShadowRoot | NodeKind::Document) {
            return false;
        }
        if template_owners.is_some_and(|owners| owners.contains_key(&id)) {
            return false;
        }
        current = links.parent;
    }
    false
}

fn containing_shadow_root(doc: &Document, node: NodeId) -> Option<NodeId> {
    if !doc.has_shadow_roots() {
        return None;
    }
    let mut current = doc.links(node).and_then(|links| links.parent);
    while let Some(id) = current {
        let links = doc.links(id)?;
        if links.kind == NodeKind::ShadowRoot {
            return Some(id);
        }
        if links.kind == NodeKind::Document {
            return None;
        }
        current = links.parent;
    }
    None
}

fn ancestor_path(doc: &Document, node: NodeId) -> SmallVec<[NodeId; 16]> {
    let mut path = SmallVec::new();
    let mut current = Some(node);
    while let Some(id) = current {
        path.push(id);
        current = doc.links(id).and_then(|links| links.parent);
    }
    path.reverse();
    path
}

fn cmp_in_same_tree(doc: &Document, a: NodeId, b: NodeId) -> Ordering {
    if a == b {
        return Ordering::Equal;
    }
    let path_a = ancestor_path(doc, a);
    let path_b = ancestor_path(doc, b);
    let common = path_a
        .iter()
        .zip(path_b.iter())
        .take_while(|(x, y)| x == y)
        .count();
    if common == path_a.len() || common == path_b.len() {
        return path_a.len().cmp(&path_b.len());
    }
    let parent = path_a[common - 1];
    let child_a = path_a[common];
    let child_b = path_b[common];
    let mut child = doc.links(parent).and_then(|links| links.first_child());
    while let Some(id) = child {
        if id == child_a {
            return Ordering::Less;
        }
        if id == child_b {
            return Ordering::Greater;
        }
        child = doc.links(id).and_then(|links| links.next_sibling);
    }
    Ordering::Equal
}

fn document_elements_with_id<'a, 'b>(
    doc: &Document,
    doc_node: NodeId,
    id: &AtomIdent,
) -> Result<&'b [WaveNode<'a>], ()> {
    if doc_node != doc.root() {
        return Err(());
    }
    if doc.scripting()
        && doc
            .rare_doc
            .as_deref()
            .is_some_and(|rare| !rare.template_owners.is_empty())
    {
        return Err(());
    }
    elements_with_id_in_scope(doc, id, |node| is_in_document_tree(doc, node))
}

fn shadow_elements_with_id<'a, 'b>(
    doc: &Document,
    shadow: NodeId,
    id: &AtomIdent,
) -> Result<&'b [WaveNode<'a>], ()> {
    if doc
        .rare_doc
        .as_deref()
        .is_some_and(|rare| !rare.template_owners.is_empty())
    {
        return Err(());
    }
    elements_with_id_in_scope(doc, id, |node| {
        containing_shadow_root(doc, node) == Some(shadow)
    })
}

#[allow(unsafe_code)]
fn elements_with_id_in_scope<'a, 'b>(
    doc: &Document,
    id: &AtomIdent,
    in_scope: impl Fn(NodeId) -> bool,
) -> Result<&'b [WaveNode<'a>], ()> {
    if !QUERY_ID_SCRATCH.with(|scratch| scratch.active.get()) {
        return Err(());
    }
    let id_str: &str = &id.0;
    if id_str.is_empty() || doc.is_quirks_mode() {
        return Err(());
    }
    let Some(rare) = doc.rare_doc.as_deref() else {
        return Ok(&[]);
    };
    let mut first: Option<NodeId> = None;
    let mut rest: SmallVec<[NodeId; 8]> = SmallVec::new();
    let mut overflowed = false;
    let name_of = |node: NodeId| {
        doc.element(node)
            .and_then(|el| el.id_str(&doc.attr_pool, &doc.strings))
    };
    let index = rare
        .id_index
        .table(|| doc.build_fragment_index(crate::FragmentKey::Id));
    index.for_each(id_str, &name_of, |node| {
        if overflowed || !in_scope(node) {
            return;
        }
        if first.is_none() {
            first = Some(node);
            return;
        }
        if rest.len() + 1 >= MAX_SORTED_ID_MATCHES {
            overflowed = true;
            return;
        }
        rest.push(node);
    });
    if overflowed {
        return Err(());
    }
    let Some(first) = first else {
        return Ok(&[]);
    };
    if rest.is_empty() {
        // SAFETY: `QUERY_ID_SCRATCH` is active for this query and outlives `'b`.
        return Ok(unsafe { store_query_id_slice(&[handle(first)]) });
    }
    let mut all: SmallVec<[NodeId; 16]> = SmallVec::with_capacity(rest.len() + 1);
    all.push(first);
    all.extend(rest);
    all.sort_by(|&a, &b| cmp_in_same_tree(doc, a, b));
    all.dedup();
    let nodes: SmallVec<[WaveNode<'static>; 16]> = all.into_iter().map(handle).collect();
    // SAFETY: `QUERY_ID_SCRATCH` is active for this query and outlives `'b`.
    Ok(unsafe { store_query_id_slice(&nodes) })
}

#[rustfmt::skip]
impl<'a> TDocument for WaveNode<'a> {
    type ConcreteNode = WaveNode<'a>;
    fn as_node(&self) -> Self::ConcreteNode { *self }
    fn is_html_document(&self) -> bool { !self.doc().is_xml() }
    fn quirks_mode(&self) -> style::context::QuirksMode { self.doc().quirks_mode() }
    fn shared_lock(&self) -> &style::shared_lock::SharedRwLock { self.doc().shared_lock() }
    fn elements_with_id<'b>(&self, id: &AtomIdent) -> Result<&'b [WaveNode<'a>], ()>
    where
        Self: 'b,
    {
        document_elements_with_id(self.doc(), self.id, id)
    }
}

#[rustfmt::skip]
impl<'a> TShadowRoot for WaveNode<'a> {
    type ConcreteNode = WaveNode<'a>;
    fn as_node(&self) -> Self::ConcreteNode { *self }
    fn host(&self) -> <Self::ConcreteNode as TNode>::ConcreteElement {
        let host = self.doc().shadow_root_data(self.node_id()).expect("host on non-shadow-root").host;
        self.node(host)
    }
    fn style_data<'b>(&self) -> Option<&'b style::stylist::CascadeData> where Self: 'b {
        Some(self.doc().shadow_root_data(self.node_id())?.cascade_data.as_ref())
    }
    fn elements_with_id<'b>(&self, id: &AtomIdent) -> Result<&'b [WaveNode<'a>], ()>
    where
        Self: 'b,
    {
        shadow_elements_with_id(self.doc(), self.id, id)
    }
}

#[inline]
fn flat_parent_element(doc: &Document, id: NodeId) -> Option<NodeId> {
    if !doc.has_shadow_roots() && doc.assigned_slot.is_empty() {
        let parent = doc.links(id)?.parent?;
        return (doc.links(parent)?.kind == NodeKind::Element).then_some(parent);
    }
    if !doc.assigned_slot.is_empty() {
        if let Some(&slot) = doc.assigned_slot.get(&id) {
            return Some(slot);
        }
    }
    let parent = doc.links(id)?.parent?;
    match doc.links(parent)?.kind {
        NodeKind::ShadowRoot => doc.shadow_root_data(parent).map(|data| data.host),
        NodeKind::Element => Some(parent),
        _ => None,
    }
}

pub struct TraversalChildren<'a> {
    doc: &'a Document,
    next: Option<NodeId>,
    assigned: Option<(&'a [NodeId], usize)>,
}

impl<'a> Iterator for TraversalChildren<'a> {
    type Item = WaveNode<'a>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if let Some((nodes, index)) = &mut self.assigned {
            let id = *nodes.get(*index)?;
            *index += 1;
            return Some(handle(id));
        }
        let id = self.next?;
        self.next = self.doc.links(id).and_then(|links| links.next_sibling);
        Some(handle(id))
    }
}

#[rustfmt::skip]
impl<'a> TNode for WaveNode<'a> {
    type ConcreteElement = WaveNode<'a>;
    type ConcreteDocument = WaveNode<'a>;
    type ConcreteShadowRoot = WaveNode<'a>;
    #[inline] fn parent_node(&self) -> Option<Self> { self.link(|l| l.parent) }
    #[inline] fn first_child(&self) -> Option<Self> {
        if QUERY_TEMPLATE_CONTENTS.with(|flag| flag.get()) && self.doc().scripting() {
            if let Some(el) = self.element() {
                if el.ns().is_html() && &**self.doc().tag_name(el) == "template" {
                    if let Some(contents) = el.template_contents() {
                        return self
                            .doc()
                            .links(contents)
                            .and_then(|links| links.first_child())
                            .map(|id| self.node(id));
                    }
                }
            }
        }
        self.link(|l| l.first_child())
    }
    #[inline] fn last_child(&self) -> Option<Self> { self.doc().last_child(self.node_id()).map(|id| self.node(id)) }
    #[inline] fn prev_sibling(&self) -> Option<Self> { self.doc().prev_sibling(self.node_id()).map(|id| self.node(id)) }
    #[inline] fn next_sibling(&self) -> Option<Self> { self.link(|l| l.next_sibling) }
    fn owner_doc(&self) -> Self::ConcreteDocument { self.node(self.doc().root()) }
    fn is_in_document(&self) -> bool { is_in_document_tree(self.doc(), self.node_id()) }
    #[inline] fn traversal_parent(&self) -> Option<Self::ConcreteElement> {
        flat_parent_element(self.doc(), self.node_id()).map(|id| self.node(id))
    }
    fn opaque(&self) -> OpaqueNode { OpaqueNode(self.node_id().raw() as usize) }
    fn debug_id(self) -> usize { self.node_id().raw() as usize }
    fn as_element(&self) -> Option<Self::ConcreteElement> {
        (self.kind() == Some(NodeKind::Element)).then_some(*self)
    }
    fn as_document(&self) -> Option<Self::ConcreteDocument> {
        (self.kind() == Some(NodeKind::Document)).then_some(*self)
    }
    fn as_shadow_root(&self) -> Option<Self::ConcreteShadowRoot> {
        (self.kind() == Some(NodeKind::ShadowRoot)).then_some(*self)
    }
}

#[rustfmt::skip]
impl<'a> selectors::Element for WaveNode<'a> {
    type Impl = SelectorImpl;
    fn opaque(&self) -> OpaqueElement {
        let raw = self.id.raw() as usize;
        OpaqueElement::from_ptr(NonNull::new(raw as *mut ()).expect("node id is non-zero"))
    }
    #[inline]
    fn parent_element(&self) -> Option<Self> {
        let doc = self.doc();
        let id = self.id;
        let parent = doc.links(id)?.parent?;
        if doc.links(parent)?.kind == NodeKind::Element {
            Some(self.node(parent))
        } else {
            None
        }
    }
    #[inline]
    fn parent_node_is_shadow_root(&self) -> bool {
        let doc = self.doc();
        doc.links(self.id)
            .and_then(|links| links.parent)
            .and_then(|parent| doc.links(parent))
            .is_some_and(|links| links.kind == NodeKind::ShadowRoot)
    }
    fn assigned_slot(&self) -> Option<Self> {
        let doc = self.doc();
        if doc.assigned_slot.is_empty() {
            return None;
        }
        doc.assigned_slot.get(&self.node_id()).copied().map(|id| self.node(id))
    }
    fn containing_shadow_host(&self) -> Option<Self> {
        TElement::containing_shadow(self).map(|root| TShadowRoot::host(&root))
    }
    fn is_pseudo_element(&self) -> bool { false }
    #[inline(always)]
    fn prev_sibling_element(&self) -> Option<Self> {
        let doc = self.doc();
        let mut after = self.id;
        let mut cur = doc.links(after)?.prev_sibling_raw?;
        loop {
            let clinks = doc.links(cur)?;
            if clinks.next_sibling != Some(after) {
                return None;
            }
            if clinks.kind == NodeKind::Element {
                return Some(self.node(cur));
            }
            after = cur;
            cur = clinks.prev_sibling_raw?;
        }
    }
    #[inline(always)]
    fn next_sibling_element(&self) -> Option<Self> {
        let doc = self.doc();
        let mut cur = doc.links(self.id)?.next_sibling;
        while let Some(cid) = cur {
            let clinks = doc.links(cid)?;
            if clinks.kind == NodeKind::Element {
                return Some(self.node(cid));
            }
            cur = clinks.next_sibling;
        }
        None
    }
    #[inline(always)]
    fn first_element_child(&self) -> Option<Self> {
        let doc = self.doc();
        let id = self.id;
        let mut cur = if QUERY_TEMPLATE_CONTENTS.with(|flag| flag.get()) && doc.scripting() {
            self.first_child().map(|node| node.id)
        } else {
            doc.links(id)?.first_child()
        };
        while let Some(cid) = cur {
            let clinks = doc.links(cid)?;
            if clinks.kind == NodeKind::Element {
                return Some(self.node(cid));
            }
            cur = clinks.next_sibling;
        }
        None
    }
    #[inline(always)]
    fn is_html_element_in_html_document(&self) -> bool {
        let doc = self.doc();
        !doc.is_xml() && doc.element(self.id).is_some_and(|el| el.ns().is_html())
    }
    #[inline(always)] fn has_local_name(&self, local_name: &M5LocalName) -> bool {
        let doc = self.doc();
        let Some(el) = doc.element(self.id) else { return false; };
        if *doc.tag_name(el) == *local_name {
            return true;
        }
        // Nearly every element is an HTML one, whose name is never folded.
        !el.ns().is_html() && local_name_matches_slow(doc, el, local_name)
    }
    #[inline(always)] fn has_namespace(&self, ns: &M5Namespace) -> bool {
        let Some(el) = self.doc().element(self.id) else { return false; };
        if el.ns() == NamespaceId::Custom {
            return el.custom_namespace() == Some(ns);
        }
        namespace_atom(el.ns()) == ns
    }
    #[inline(always)] fn is_html_slot_element(&self) -> bool {
        self.doc().html_tag(self.id) == Some(&local_name!("slot"))
    }
    #[inline] fn is_same_type(&self, other: &Self) -> bool {
        let doc = self.doc();
        let (Some(a), Some(b)) = (doc.element(self.id), doc.element(other.id)) else {
            return false;
        };
        a.name == b.name
    }
    fn attr_matches(
        &self,
        ns: &NamespaceConstraint<&style::Namespace>,
        local_name: &style::LocalName,
        operation: &AttrSelectorOperation<&AtomString>,
    ) -> bool {
        let doc = self.doc();
        let Some(el) = doc.element(self.id) else { return false; };
        let fold = !doc.is_xml() && !el.ns().is_html();
        let pool = doc.attr_pool();
        el.attrs(pool).iter().enumerate().any(|(index, attr)| {
            if !attr_local_matches_fold(pool.names.name(attr.name), &local_name.0, fold) { return false; }
            let attr_ns = attr.name.ns();
            let ns_matches = match ns {
                NamespaceConstraint::Any => true,
                NamespaceConstraint::Specific(expected) => {
                    if attr_ns == NamespaceId::Custom {
                        let slot = el.attr_start + index as u32;
                        pool.custom_attr_ns(slot) == Some(&expected.0)
                    } else {
                        namespace_atom(attr_ns) == &expected.0
                    }
                }
            };
            ns_matches && attr_value_matches(doc, attr.value, operation)
        })
    }
    #[inline(always)]
    fn has_attr_in_no_namespace(&self, local_name: &style::LocalName) -> bool {
        let doc = self.doc();
        let Some(el) = doc.element(self.id) else { return false; };
        let fold = !doc.is_xml() && !el.ns().is_html();
        let pool = doc.attr_pool();
        el.attrs(pool).iter().any(|attr| {
            attr.name.ns() == NamespaceId::None
                && attr_local_matches_fold(pool.names.name(attr.name), &local_name.0, fold)
        })
    }
    #[inline(always)]
    fn attr_matches_in_no_namespace(
        &self,
        local_name: &style::LocalName,
        operation: &AttrSelectorOperation<&AtomString>,
    ) -> bool {
        let doc = self.doc();
        let Some(el) = doc.element(self.id) else { return false; };
        let fold = !doc.is_xml() && !el.ns().is_html();
        let pool = doc.attr_pool();
        el.attrs(pool).iter().any(|attr| {
            attr.name.ns() == NamespaceId::None
                && attr_local_matches_fold(pool.names.name(attr.name), &local_name.0, fold)
                && attr_value_matches(doc, attr.value, operation)
        })
    }
    #[inline(always)]
    fn match_non_ts_pseudo_class(
        &self,
        pseudo_class: &NonTSPseudoClass,
        _context: &mut MatchingContext<SelectorImpl>,
    ) -> bool {
        let state = self
            .doc()
            .element(self.id)
            .map_or(ElementState::empty(), |el| el.state());
        match pseudo_class {
            NonTSPseudoClass::Lang(lang) => self.matches_lang(lang),
            NonTSPseudoClass::Dir(dir) => self.matches_dir(dir),
            _ => {
                let flag = pseudo_class.state_flag();
                !flag.is_empty() && state.intersects(flag)
            }
        }
    }
    fn match_pseudo_element(
        &self,
        _pe: &PseudoElement,
        _context: &mut MatchingContext<SelectorImpl>,
    ) -> bool { false }
    fn apply_selector_flags(&self, flags: ElementSelectorFlags) {
        let self_flags = flags.for_self();
        if !self_flags.is_empty() {
            self.or_selector_flags(self_flags);
        }
        let parent_flags = flags.for_parent();
        if parent_flags.is_empty() {
            return;
        }
        if let Some(parent) = self.parent_node() {
            parent.or_selector_flags(parent_flags);
        }
    }
    #[inline(always)] fn is_link(&self) -> bool {
        self.element().is_some_and(|el| el.flags & EL_IS_LINK != 0)
    }
    #[inline(always)]
    fn has_id(&self, id: &AtomIdent, case_sensitivity: CaseSensitivity) -> bool {
        let doc = self.doc();
        let Some(el) = doc.element(self.id) else { return false; };
        let Some(interned) = el.id_value(&doc.attr_pool) else {
            return false;
        };
        let el_id = doc.strings.get(interned);
        if el_id.is_empty() {
            return false;
        }
        let expected: &str = &id.0;
        match case_sensitivity {
            CaseSensitivity::CaseSensitive => {
                bytes_eq(el_id.as_bytes(), expected.as_bytes())
            }
            CaseSensitivity::AsciiCaseInsensitive => has_id_fold_slow(el_id, expected),
        }
    }
    #[inline(always)]
    fn has_class(&self, search_name: &AtomIdent, case_sensitivity: CaseSensitivity) -> bool {
        let doc = self.doc();
        let Some(el) = doc.element(self.id) else { return false; };
        // Selectors ask this of every ancestor, and most elements have no class.
        if el.class_len() == 0 {
            return false;
        }
        let classes = el.classes(&doc.attr_pool);
        match case_sensitivity {
            CaseSensitivity::CaseSensitive => classes.iter().any(|class| class == search_name),
            CaseSensitivity::AsciiCaseInsensitive => has_class_fold_slow(classes, search_name),
        }
    }
    fn has_custom_state(&self, _name: &AtomIdent) -> bool { false }
    fn imported_part(&self, name: &AtomIdent) -> Option<AtomIdent> {
        let el = self.element()?;
        if el.flags & EL_HAS_EXPORTPARTS == 0 { return None; }
        let doc = self.doc();
        let expected: &str = &name.0;
        let attr = doc.attr(self.node_id(), &local_name!("exportparts"))?;
        for (inner, outer) in parse_exportparts(attr) {
            if outer == expected { return Some(AtomIdent::from(inner)); }
        }
        None
    }
    fn is_part(&self, name: &AtomIdent) -> bool {
        if in_same_shadow_part_collection() { return false; }
        let Some(el) = self.element() else { return false; };
        if el.flags & EL_HAS_PART == 0 { return false; }
        let doc = self.doc();
        let expected: &str = &name.0;
        doc.attr(self.node_id(), &local_name!("part"))
            .is_some_and(|value| value.split_ascii_whitespace().any(|part| part == expected))
    }
    fn is_empty(&self) -> bool {
        let doc = self.doc();
        let mut child = self.links().and_then(|links| links.first_child());
        while let Some(id) = child {
            let Some(links) = doc.links(id) else { return true; };
            let content = links.kind == NodeKind::Element
                || (links.kind == NodeKind::Text && doc.text(id).is_some_and(|t| !t.is_empty()));
            if content { return false; }
            child = links.next_sibling;
        }
        true
    }
    #[inline(always)]
    fn is_root(&self) -> bool {
        let doc = self.doc();
        doc.links(self.id)
            .and_then(|links| links.parent)
            .is_some_and(|parent| parent == doc.root())
    }
    fn add_element_unique_hashes(&self, filter: &mut selectors::bloom::BloomFilter) -> bool {
        TElement::each_relevant_bloom_hash(self, |hash| {
            filter.insert_hash(hash & BLOOM_HASH_MASK);
        });
        true
    }
}

#[rustfmt::skip]
impl<'doc> TElement for WaveNode<'doc> {
    type ConcreteNode = WaveNode<'doc>;
    type TraversalChildrenIterator = TraversalChildren<'doc>;
    fn as_node(&self) -> Self::ConcreteNode { *self }
    #[inline] fn traversal_children(&self) -> LayoutIterator<Self::TraversalChildrenIterator> {
        let doc = self.doc();
        let Some(el) = self.element() else {
            return LayoutIterator(TraversalChildren { doc, next: None, assigned: None });
        };
        if QUERY_TEMPLATE_CONTENTS.with(|flag| flag.get())
            && doc.scripting()
            && el.ns().is_html()
            && &**doc.tag_name(el) == "template"
        {
            if let Some(contents) = el.template_contents() {
                let next = doc.links(contents).and_then(|links| links.first_child());
                return LayoutIterator(TraversalChildren { doc, next, assigned: None });
            }
        }
        if QUERY_LIGHT_TREE.with(|flag| flag.get()) {
            let next = doc.links(self.node_id()).and_then(|links| links.first_child());
            return LayoutIterator(TraversalChildren { doc, next, assigned: None });
        }
        if !doc.has_shadow_roots() && doc.slot_assignments.is_empty() {
            let next = doc.links(self.node_id()).and_then(|links| links.first_child());
            return LayoutIterator(TraversalChildren { doc, next, assigned: None });
        }
        if let Some(shadow) = el.shadow_root() {
            let next = doc.links(shadow).and_then(|links| links.first_child());
            return LayoutIterator(TraversalChildren { doc, next, assigned: None });
        }
        if el.ns().is_html() && &**doc.tag_name(el) == "slot" {
            if let Some(nodes) = doc.slot_assignments.get(&self.node_id()).filter(|n| !n.is_empty()) {
                let assigned = Some((nodes.as_slice(), 0));
                return LayoutIterator(TraversalChildren { doc, next: None, assigned });
            }
        }
        let next = doc.links(self.node_id()).and_then(|links| links.first_child());
        LayoutIterator(TraversalChildren { doc, next, assigned: None })
    }
    fn slotted_nodes(&self) -> &[Self::ConcreteNode] {
        let doc = self.doc();
        let Some(nodes) = doc.slotted_handles.get(&self.node_id()) else {
            return &[];
        };
        nodes.as_slice()
    }
    fn for_each_traversal_child_element<F>(&self, mut f: F)
    where
        F: FnMut(Self),
    {
        let doc = self.doc();
        // An offscreen `content-visibility: auto` container keeps its children unstyled.
        if doc.is_subtree_style_skipped(self.id) {
            return;
        }
        if !QUERY_TEMPLATE_CONTENTS.with(|flag| flag.get())
            && !QUERY_LIGHT_TREE.with(|flag| flag.get())
            && !doc.has_shadow_roots()
            && doc.slot_assignments.is_empty()
        {
            let mut cur = doc.links(self.id).and_then(|links| links.first_child());
            while let Some(cid) = cur {
                let Some(links) = doc.links(cid) else { break; };
                if links.kind == NodeKind::Element {
                    f(self.node(cid));
                }
                cur = links.next_sibling;
            }
            return;
        }
        for child_node in self.traversal_children() {
            if let Some(child) = child_node.as_element() {
                f(child);
            }
        }
    }
    #[inline(always)] fn is_html_element(&self) -> bool { self.element().is_some_and(|el| el.ns().is_html()) }
    #[inline(always)] fn is_mathml_element(&self) -> bool { self.element().is_some_and(|el| el.ns() == NamespaceId::MathMl) }
    #[inline(always)] fn is_svg_element(&self) -> bool { self.element().is_some_and(|el| el.ns().is_svg()) }
    fn inheritance_parent(&self) -> Option<Self> { TNode::traversal_parent(self) }
    #[inline(always)] fn style_attribute(&self) -> Option<ArcBorrow<'_, Locked<PropertyDeclarationBlock>>> {
        self.element()?.inline_style().map(|arc| arc.borrow_arc())
    }
    #[inline] fn fast_sharing_flags(&self, shared: &SharedStyleContext) -> Option<u16> {
        let doc = self.doc();
        Some(doc.element(self.id).map_or(0, |el| self.sharing_flags(doc, el, shared)))
    }
    #[inline] fn fast_sharing_key_and_flags(
        &self,
        parent_ptr: usize,
        shared: &SharedStyleContext,
    ) -> Option<(u32, u16)> {
        let doc = self.doc();
        let el = doc.element(self.id)?;
        Some(self.sharing_key_and_flags_from(doc, el, parent_ptr, shared))
    }
    #[inline] fn fast_prepare_sharing(
        &self,
        parent_ptr: usize,
        shared: &SharedStyleContext,
    ) -> FastSharingPrep {
        let doc = self.doc();
        let Some(el) = doc.element(self.id) else { return FastSharingPrep::Fallback; };
        if el.may_have_animations() && self.has_animations(shared) {
            return FastSharingPrep::Unshareable;
        }
        let (key, flags) = self.sharing_key_and_flags_from(doc, el, parent_ptr, shared);
        FastSharingPrep::Shareable(key, flags)
    }
    #[inline] fn fast_same_sharing_basics(&self, other: Self, shared: &SharedStyleContext) -> Option<bool> {
        let doc = self.doc();
        let (Some(a), Some(b)) = (doc.element(self.id), doc.element(other.id)) else {
            return None;
        };
        if a.name != b.name
            || element_namespace(a) != element_namespace(b)
            || a.state() != b.state()
        {
            return Some(false);
        }
        let classes_a = a.classes(&doc.attr_pool);
        let classes_b = b.classes(&doc.attr_pool);
        if classes_a.len() != classes_b.len() {
            return Some(false);
        }
        if b.may_have_animations() && other.has_animations(shared) {
            return Some(false);
        }
        if classes_a == classes_b {
            return Some(true);
        }
        if classes_a.len() <= 1 || classes_a.len() > REASONABLE_CLASS_LIST_SIZE {
            return Some(false);
        }
        None
    }
    fn animation_rule(&self, context: &SharedStyleContext) -> Option<ServoArc<Locked<PropertyDeclarationBlock>>> {
        if !self.may_have_animations() { return None; }
        let key = AnimationSetKey::new_for_non_pseudo(self.opaque());
        context.animations.get_animation_declarations(
            &key,
            context.current_time_for_animations,
            &self.doc().shared_lock,
        )
    }
    fn transition_rule(&self, context: &SharedStyleContext) -> Option<ServoArc<Locked<PropertyDeclarationBlock>>> {
        if !self.may_have_animations() { return None; }
        let key = AnimationSetKey::new_for_non_pseudo(self.opaque());
        context.animations.get_transition_declarations(
            &key,
            context.current_time_for_animations,
            &self.doc().shared_lock,
        )
    }
    #[inline(always)] fn state(&self) -> ElementState {
        self.element().map_or(ElementState::empty(), |el| el.state())
    }
    #[inline(always)] fn has_part_attr(&self) -> bool { self.element().is_some_and(|el| el.flags & EL_HAS_PART != 0) }
    #[inline(always)] fn exports_any_part(&self) -> bool { self.element().is_some_and(|el| el.flags & EL_HAS_EXPORTPARTS != 0) }
    #[inline] fn id(&self) -> Option<&Atom> { None }
    #[inline] fn id_str(&self) -> Option<&str> {
        let el = self.element()?;
        let doc = self.doc();
        el.id_str(&doc.attr_pool, &doc.strings)
    }
    #[inline] fn class_slice(&self) -> Option<&[AtomIdent]> {
        let el = self.element()?;
        Some(el.classes(&self.doc().attr_pool))
    }
    fn each_class<F>(&self, mut callback: F) where F: FnMut(&AtomIdent) {
        let doc = self.doc();
        if let Some(el) = doc.element(self.id) {
            for class in el.classes(&doc.attr_pool) { callback(class); }
        }
    }
    #[inline]
    fn each_relevant_bloom_hash<F: FnMut(u32)>(&self, mut f: F) {
        let doc = self.doc();
        let Some(el) = doc.element(self.id) else { return; };
        f(doc.tag_name(el).get_hash32());
        f(element_namespace(el).get_hash32());
        if let Some(id) = el.id_str(&doc.attr_pool, &doc.strings) {
            f(id_hash32(id));
        }
        for class in el.classes(&doc.attr_pool) {
            f(class.get_hash32());
        }
        let pool = doc.attr_pool();
        for attr in el.attrs(pool) {
            let name = pool.names.name(attr.name);
            if *name != local_name!("class")
                && *name != local_name!("id")
                && *name != local_name!("style")
            {
                f(name.get_hash32());
            }
        }
    }
    fn each_part<F>(&self, mut callback: F) where F: FnMut(&AtomIdent) {
        let Some(el) = self.element() else { return; };
        if el.flags & EL_HAS_PART == 0 { return; }
        let doc = self.doc();
        if let Some(attr) = doc.attr(self.node_id(), &local_name!("part")) {
            let _guard = CellGuard::update(&PART_COLLECTION_DEPTH, |depth| {
                depth.saturating_add(1)
            });
            for token in attr.split_ascii_whitespace() {
                let part = AtomIdent::from(token);
                callback(&part);
            }
        }
    }
    fn each_exported_part<F>(&self, name: &AtomIdent, mut callback: F) where F: FnMut(&AtomIdent) {
        let Some(el) = self.element() else { return; };
        if el.flags & EL_HAS_EXPORTPARTS == 0 { return; }
        let doc = self.doc();
        let expected: &str = &name.0;
        let Some(attr) = doc.attr(self.node_id(), &local_name!("exportparts")) else { return; };
        for (inner, outer) in parse_exportparts(attr) {
            if inner == expected {
                let exported = AtomIdent::from(outer);
                callback(&exported);
            }
        }
    }
    fn each_custom_state<F>(&self, _callback: F) where F: FnMut(&AtomIdent) {}
    fn each_attr_name<F>(&self, mut callback: F) where F: FnMut(&style::LocalName) {
        let doc = self.doc();
        if let Some(el) = doc.element(self.id) {
            let pool = doc.attr_pool();
            for attr in el.attrs(pool) {
                callback(style::LocalName::cast(pool.names.name(attr.name)));
            }
        }
    }
    fn has_dirty_descendants(&self) -> bool {
        self.links().is_some_and(|links| {
            links.flags()
                & (crate::NODE_STYLE_DESCENDANT_DIRTY | crate::NODE_STYLE_SUBTREE_DIRTY)
                != 0
        })
    }
    fn has_snapshot(&self) -> bool {
        self.links().is_some_and(|links| links.flags() & crate::NODE_HAS_SNAPSHOT != 0)
    }
    fn handled_snapshot(&self) -> bool {
        self.links().is_some_and(|links| links.flags() & crate::NODE_HANDLED_SNAPSHOT != 0)
    }
    #[allow(unsafe_code)]
    unsafe fn set_handled_snapshot(&self) {
        if let Some(links) = self.links() {
            links.or_flags(crate::NODE_HANDLED_SNAPSHOT);
        }
    }
    #[allow(unsafe_code)]
    unsafe fn set_dirty_descendants(&self) {
        self.doc().flag_style_dirty_descendants(self.node_id());
    }
    #[allow(unsafe_code)]
    unsafe fn unset_dirty_descendants(&self) {
        if let Some(links) = self.links() {
            links.clear_flags(NODE_STYLE_DESCENDANT_DIRTY);
        }
    }
    fn store_children_to_process(&self, _n: isize) {}
    fn did_process_child(&self) -> isize { 0 }
    #[inline]
    #[allow(unsafe_code)]
    unsafe fn ensure_data(&self) -> ElementDataMut<'_> {
        self.stylo_data().expect("ensure_data on non-element").borrow_mut()
    }
    #[allow(unsafe_code)]
    unsafe fn clear_data(&self) {
        if let Some(data) = self.stylo_data() {
            *data.borrow_mut() = style::data::ElementData::default();
        }
    }
    #[inline] fn has_data(&self) -> bool {
        self.stylo_data().is_some_and(|data| data.borrow().has_styles())
    }
    #[inline] fn borrow_data(&self) -> Option<ElementDataRef<'_>> {
        Some(self.stylo_data()?.borrow())
    }
    #[inline] fn mutate_data(&self) -> Option<ElementDataMut<'_>> {
        let data = self.stylo_data()?;
        if !data.borrow().has_styles() {
            return None;
        }
        Some(data.borrow_mut())
    }
    fn skip_item_display_fixup(&self) -> bool { false }
    #[inline] fn has_non_document_style_data(&self) -> bool {
        let doc = self.doc();
        doc.has_shadow_roots() || !doc.assigned_slot.is_empty()
    }
    #[inline(always)] fn may_have_animations(&self) -> bool {
        self.element().is_some_and(|el| el.may_have_animations())
    }
    fn set_may_have_animations(&self) {
        if let Some(el) = self.element() {
            el.set_may_have_animations();
        }
    }
    fn has_animations(&self, context: &SharedStyleContext) -> bool {
        if !self.may_have_animations() { return false; }
        let key = AnimationSetKey::new_for_non_pseudo(self.opaque());
        context.animations.has_active_animations_or_transitions(&key)
    }
    fn has_css_animations(&self, context: &SharedStyleContext, pseudo_element: Option<PseudoElement>) -> bool {
        if !self.may_have_animations() { return false; }
        let key = AnimationSetKey::new(self.opaque(), pseudo_element);
        context.animations.has_active_animations(&key)
    }
    fn has_css_transitions(&self, context: &SharedStyleContext, pseudo_element: Option<PseudoElement>) -> bool {
        if !self.may_have_animations() { return false; }
        let key = AnimationSetKey::new(self.opaque(), pseudo_element);
        context.animations.has_active_transitions(&key)
    }
    #[inline(always)] fn shadow_root(&self) -> Option<<Self::ConcreteNode as TNode>::ConcreteShadowRoot> {
        self.doc()
            .element(self.id)
            .and_then(|el| el.shadow_root())
            .map(|id| self.node(id))
    }
    #[inline] fn containing_shadow(&self) -> Option<<Self::ConcreteNode as TNode>::ConcreteShadowRoot> {
        let doc = self.doc();
        if !doc.has_shadow_roots() {
            return None;
        }
        let mut cur = doc.links(self.id).and_then(|links| links.parent);
        while let Some(id) = cur {
            let links = doc.links(id)?;
            if links.kind == NodeKind::ShadowRoot { return Some(self.node(id)); }
            cur = links.parent;
        }
        None
    }
    fn get_attr(&self, attr: &style::LocalName, namespace: &style::Namespace) -> Option<String> {
        let doc = self.doc();
        let el = doc.element(self.id)?;
        let ns = NamespaceId::from_markup5ever(&namespace.0);
        // On an HTML element attr() looks up the lowercased name, so it must not find an
        // attribute that setAttributeNS stored with capitals.
        let name = if el.ns().is_html() && !doc.is_xml() {
            attr.0.to_ascii_lowercase()
        } else {
            attr.0.clone()
        };
        let pool = doc.attr_pool();
        el.attrs(pool)
            .iter()
            .enumerate()
            .find(|(index, entry)| {
                if pool.names.name(entry.name) != &name {
                    return false;
                }
                if ns == NamespaceId::Custom {
                    let slot = el.attr_start + *index as u32;
                    pool.custom_attr_ns(slot) == Some(&namespace.0)
                } else {
                    entry.name.ns() == ns
                }
            })
            .map(|(_, entry)| doc.strings.get(entry.value).to_owned())
    }
    fn lang_attr(&self) -> Option<AtomString> {
        self.element_lang().map(AtomString::from)
    }
    fn match_element_lang(
        &self,
        override_lang: Option<Option<style::selector_parser::AttrValue>>,
        value: &style::selector_parser::Lang,
    ) -> bool {
        if let Some(override_lang) = override_lang {
            let lang = override_lang.as_ref().map_or("", |v| v.as_ref());
            return lang_tag_matches(lang, value);
        }
        self.matches_lang(value)
    }
    fn is_html_document_body_element(&self) -> bool {
        let doc = self.doc();
        let id = self.id;
        let Some(el) = doc.element(id) else { return false; };
        if *doc.tag_name(el) != local_name!("body") {
            return false;
        }
        doc.links(id)
            .and_then(|links| links.parent)
            .and_then(|parent| doc.element(parent))
            .is_some_and(|parent| *doc.tag_name(parent) == local_name!("html"))
    }
    #[inline] fn may_have_presentational_hints(&self) -> bool {
        let doc = self.doc();
        let Some(el) = doc.element(self.id) else { return false; };
        self.may_have_presentational_hints_for(doc, el)
    }
    fn synthesize_presentational_hints_for_legacy_attributes<'a, V>(
        &self,
        _visited_handling: VisitedHandlingMode,
        hints: &mut V,
    ) where
        V: Push<ApplicableDeclarationBlock<'a>>,
        Self: 'a,
    {
        if let Some(css) = self.hint_css() {
            push_hint_block(self.doc(), &css, hints);
        }
    }
    #[inline] fn may_have_shadow_context(&self) -> bool {
        self.doc().has_shadow_roots()
    }
    #[inline] fn local_name(&self) -> &M5LocalName {
        let doc = self.doc();
        let el = self.element().expect("local_name on non-element");
        doc.tag_name(el)
    }
    #[inline] fn namespace(&self) -> &M5Namespace {
        let el = self.element().expect("namespace on non-element");
        element_namespace(el)
    }
    fn query_container_size(
        &self,
        display: &style::values::specified::Display,
    ) -> euclid::default::Size2D<Option<app_units::Au>> {
        if display.is_contents() {
            return euclid::default::Size2D::new(None, None);
        }
        crate::size_containers::note_size_lookup();
        let doc = self.doc();
        let node = self.node_id();
        let (width, height) = doc.container_size(node).unwrap_or((0.0, 0.0));
        let width_au = app_units::Au::from_f32_px(width.max(0.0));
        let height_au = app_units::Au::from_f32_px(height.max(0.0));
        let container_type = doc.with_computed_style(node, |cv| *cv.get_box().get_container_type());
        match container_type {
            Some(kind) if kind.intersects(ContainerType::SIZE) => {
                euclid::default::Size2D::new(Some(width_au), Some(height_au))
            }
            Some(kind) if kind.intersects(ContainerType::INLINE_SIZE) => {
                let horizontal = doc
                    .with_computed_style(node, |cv| cv.writing_mode.is_horizontal())
                    .unwrap_or(true);
                if horizontal {
                    euclid::default::Size2D::new(Some(width_au), None)
                } else {
                    euclid::default::Size2D::new(None, Some(height_au))
                }
            }
            Some(_) => euclid::default::Size2D::new(None, None),
            None => euclid::default::Size2D::new(Some(width_au), Some(height_au)),
        }
    }
    fn has_selector_flags(&self, flags: ElementSelectorFlags) -> bool {
        self.element()
            .is_some_and(|el| el.selector_flags().contains(flags))
    }
    fn relative_selector_search_direction(&self) -> ElementSelectorFlags {
        let flags = self
            .element()
            .map_or_else(ElementSelectorFlags::empty, |el| el.selector_flags());
        if flags.intersects(
            ElementSelectorFlags::ANCHORS_RELATIVE_SELECTOR
                | ElementSelectorFlags::ANCHORS_RELATIVE_SELECTOR_NON_SUBJECT,
        ) {
            // A fast-rejected `:has()` anchor gets no direction flag, so let the
            // invalidation reach it and re-match exactly.
            return ElementSelectorFlags::RELATIVE_SELECTOR_SEARCH_DIRECTION_ANCESTOR_SIBLING;
        }
        if flags.contains(ElementSelectorFlags::RELATIVE_SELECTOR_SEARCH_DIRECTION_ANCESTOR_SIBLING) {
            ElementSelectorFlags::RELATIVE_SELECTOR_SEARCH_DIRECTION_ANCESTOR_SIBLING
        } else if flags.contains(ElementSelectorFlags::RELATIVE_SELECTOR_SEARCH_DIRECTION_ANCESTOR) {
            ElementSelectorFlags::RELATIVE_SELECTOR_SEARCH_DIRECTION_ANCESTOR
        } else if flags.contains(ElementSelectorFlags::RELATIVE_SELECTOR_SEARCH_DIRECTION_SIBLING) {
            ElementSelectorFlags::RELATIVE_SELECTOR_SEARCH_DIRECTION_SIBLING
        } else {
            ElementSelectorFlags::empty()
        }
    }
}

fn first_line_style_changed(old: Option<&ComputedValues>, new: Option<&ComputedValues>) -> bool {
    match (old, new) {
        (None, None) => false,
        (Some(old), Some(new)) => {
            !std::ptr::eq(old, new)
                && (old.get_font() != new.get_font()
                    || old.get_inherited_text() != new.get_inherited_text()
                    || old.get_text() != new.get_text()
                    || old.get_background() != new.get_background()
                    || old.get_inherited_box() != new.get_inherited_box()
                    || old.get_effects() != new.get_effects())
        }
        _ => true,
    }
}

fn pseudo_style_needs_rebuild(
    old: Option<&ServoArc<ComputedValues>>,
    new: Option<&ServoArc<ComputedValues>>,
) -> bool {
    match (old, new) {
        (None, None) => false,
        (Some(old), Some(new)) => {
            *old.get_box().get_display() != *new.get_box().get_display()
                || *old.get_box().get_position() != *new.get_box().get_position()
                || *old.get_box().get_float() != *new.get_box().get_float()
                || !old.content_equals(new)
                || !old.counter_reset_equals(new)
                || !old.counter_increment_equals(new)
                || !old.counter_set_equals(new)
        }
        _ => true,
    }
}

/// What a change of a `::marker` style asks for. No fragment of a marker stores a transform or a
/// stacking context, so a change that stylo answers with a new one of those only repaints.
fn marker_damage(old: &ServoArc<ComputedValues>, new: &ServoArc<ComputedValues>) -> Damage {
    if pseudo_style_needs_rebuild(Some(old), Some(new)) {
        return Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT;
    }
    let damage = ServoRestyleDamage::compute_style_difference::<WaveNode<'_>>(old, new).damage;
    if damage.contains(ServoRestyleDamage::RELAYOUT) {
        Damage::LAYOUT | Damage::PAINT
    } else if damage.is_empty() {
        Damage::NONE
    } else {
        Damage::PAINT
    }
}

/// Store the `::marker` styles of the restyled list items and report which ones changed. Stylo
/// cascades them on demand, so it does not notice a change that leaves the item itself alone.
fn restyle_markers(doc: &mut Document) -> Vec<(NodeId, Damage)> {
    let (items, all_new) = RESTYLE_REPORT.with(|report| {
        let mut report = report.borrow_mut();
        let items = std::mem::take(&mut report.restyled_items);
        (items, report.all_new)
    });
    let tracks = doc.has_marker_styles() || doc.may_have_pseudo_rules(&PseudoElement::Marker);
    let items: Vec<(NodeId, Option<ServoArc<ComputedValues>>)> = if all_new && tracks {
        // Every list item got its first style in this pass, and the list holds none of them.
        let dom: &Document = doc;
        dom.iter_nodes()
            .filter_map(|(id, links)| (links.kind == NodeKind::Element).then_some(id))
            .filter(|&id| {
                with_computed_style(dom, id, |style| style.get_box().display.is_list_item())
                    == Some(true)
            })
            .map(|id| (id, None))
            .collect()
    } else {
        items
    };
    let mut changed = Vec::new();
    for (item, old_parent) in items {
        let Some(new_parent) = computed_style(doc, item) else {
            continue;
        };
        let is_item = new_parent.get_box().display.is_list_item();
        let probe = || doc.lazy_pseudo_style(item, PseudoElement::Marker, true);
        let new = is_item.then(probe).flatten();
        let old = doc.replace_marker_style(item, new.clone());
        let Some(old_parent) = old_parent else {
            continue;
        };
        if old.is_none() && new.is_none() {
            continue;
        }
        // Without a rule a marker only inherits, from the style that its item had at that time.
        // Comparing with that lets a rule that just sets a color come and go without a layout.
        let old = old.unwrap_or_else(|| doc.unmatched_marker_style(item, &old_parent));
        let new = new.unwrap_or_else(|| doc.unmatched_marker_style(item, &new_parent));
        let damage = marker_damage(&old, &new);
        if !damage.is_empty() {
            changed.push((item, damage));
        }
    }
    changed
}

struct NoPainters;

impl RegisteredSpeculativePainters for NoPainters {
    fn get(&self, _name: &Atom) -> Option<&dyn RegisteredSpeculativePainter> {
        None
    }

    fn is_empty(&self) -> bool {
        true
    }
}

static NO_PAINTERS: NoPainters = NoPainters;

struct RecalcStyle<'a> {
    shared: SharedStyleContext<'a>,
    tracks_markers: bool,
    has_last_indexes: bool,
    may_change_fixed_cb: std::sync::atomic::AtomicBool,
    /// No element had a style before this pass, so its new ones tell a consumer nothing.
    first_styles: bool,
}

impl<'a> DomTraversal<WaveNode<'a>> for RecalcStyle<'a> {
    #[allow(unsafe_code)]
    fn process_preorder<F: FnMut(WaveNode<'a>)>(
        &self,
        context: &mut style::context::StyleContext<WaveNode<'a>>,
        node: WaveNode<'a>,
        note_child: F,
    ) {
        let Some(element) = node.as_element() else {
            return;
        };
        let old_styles = element
            .borrow_data()
            .map(|data| data.styles.clone())
            .unwrap_or_default();
        // SAFETY: the single-threaded traversal owns exclusive access to each node.
        let mut data = unsafe { element.ensure_data() };
        #[cfg(test)]
        if !data.hint.is_empty() {
            RESTYLE_COUNT.with(|count| count.set(count.get() + 1));
        }
        // When an outer font changes, stylo restyles only what uses font-relative units. It does
        // not see those of a lazy `::marker`, so remember that the item got the hint.
        let has_font_hint = data
            .hint
            .intersects(RestyleHint::RESTYLE_IF_AFFECTED_BY_WM_OR_ANCESTOR_FONT);
        if self.has_last_indexes {
            let nth_index = &mut context.thread_local.selector_caches.nth_index;
            element
                .doc()
                .recall_last_index(element.node_id(), nth_index);
        }
        crate::size_containers::begin_element();
        recalc_style_at(self, context, element, &mut data, note_child);
        let node_id = element.node_id();
        let (old_primary, new_primary) = (old_styles.get_primary(), data.styles.get_primary());
        crate::size_containers::end_element(node_id, old_primary, new_primary);
        let last_index = {
            let nth_index = &mut context.thread_local.selector_caches.nth_index;
            element.doc().last_index(element.node_id(), nth_index)
        };
        let bits = data.damage.bits();
        let old_primary = old_styles.get_primary();
        let had_style = old_primary.is_some();
        // A first style makes construct damage, which gives the element its box. A layout mark on
        // top of that would only make a later style pass walk every element.
        let layout_changed =
            had_style && (bits & !ServoRestyleDamage::RECALCULATE_OVERFLOW.bits()) != 0;
        let overflow_changed = !layout_changed && (bits & !ServoRestyleDamage::REPAINT.bits()) != 0;
        let primary = data.styles.get_primary();
        let no_pseudos = old_styles.pseudos.is_empty() && data.styles.pseudos.is_empty();
        let (same_box, same_effects, same_bg, same_counters, same_pos) =
            match (old_primary, primary) {
                (Some(old), Some(new)) => (
                    std::ptr::eq(old.get_box(), new.get_box()),
                    std::ptr::eq(old.get_effects(), new.get_effects()),
                    std::ptr::eq(old.get_background(), new.get_background()),
                    std::ptr::eq(old.get_counters(), new.get_counters()),
                    std::ptr::eq(old.get_position(), new.get_position()),
                ),
                _ => (false, false, false, false, false),
            };
        if had_style && (!same_box || !same_effects) {
            self.may_change_fixed_cb
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
        let fixed_bg_changed = if had_style && no_pseudos && same_bg {
            false
        } else if !had_style {
            paints_fixed_background(&data.styles)
        } else {
            paints_fixed_background(&old_styles) != paints_fixed_background(&data.styles)
        };
        // A first-line box exists only while the element has the style.
        let (first_line_changed, first_line_appeared) = if no_pseudos {
            (false, false)
        } else {
            let old = old_styles.pseudos.get(&PseudoElement::FirstLine);
            let new = data.styles.pseudos.get(&PseudoElement::FirstLine);
            (
                first_line_style_changed(old.map(|style| &**style), new.map(|style| &**style)),
                old.is_some() != new.is_some(),
            )
        };
        let is_item = |style: Option<&ServoArc<ComputedValues>>| {
            style.is_some_and(|style| style.get_box().display.is_list_item())
        };
        let is_restyled_item = self.tracks_markers
            && (!had_style || data.is_restyle() || has_font_hint)
            && (is_item(old_primary) || is_item(primary));
        let counters_changed = if same_counters {
            false
        } else {
            match (old_primary, primary) {
                (Some(old), Some(new)) => {
                    !old.content_equals(new)
                        || !old.counter_reset_equals(new)
                        || !old.counter_increment_equals(new)
                        || !old.counter_set_equals(new)
                }
                _ => false,
            }
        };
        let box_changed = if !had_style || same_box {
            false
        } else {
            match (old_primary, primary) {
                (Some(old), Some(new)) => {
                    *old.get_box().get_display() != *new.get_box().get_display()
                        || *old.get_box().get_position() != *new.get_box().get_position()
                        || *old.get_box().get_float() != *new.get_box().get_float()
                }
                _ => true,
            }
        };
        let pseudo_changed = if !had_style || no_pseudos {
            false
        } else {
            generated_styles(&old_styles)
                .iter()
                .zip(&generated_styles(&data.styles))
                .any(|(old, new)| pseudo_style_needs_rebuild(*old, *new))
        };
        let construct_changed =
            box_changed || counters_changed || pseudo_changed || first_line_appeared;
        let fragment_changed = if !overflow_changed {
            false
        } else if no_pseudos {
            match (old_primary, primary) {
                (Some(old), Some(new)) if !same_box || !same_pos => {
                    fragment_state_changed(old, new)
                }
                _ => false,
            }
        } else {
            generated_styles(&old_styles)
                .into_iter()
                .chain([old_primary])
                .zip(generated_styles(&data.styles).into_iter().chain([primary]))
                .filter_map(|(old, new)| old.zip(new))
                .any(|(old, new)| fragment_state_changed(old, new))
        };
        let paint_changed = bits != 0 || !had_style || fixed_bg_changed || first_line_changed;
        // The parts of these controls have no stored style that could tell what changed.
        let has_parts = has_control_parts(element.doc(), node_id);
        let visible_change = replaced_styles_differ(&old_styles, &data.styles, has_parts);
        data.clear_restyle_flags_and_damage();
        drop(data);
        RESTYLE_REPORT.with(|report| {
            let mut report = report.borrow_mut();
            if let Some(last) = last_index {
                report.last_indexes.push(last);
            }
            if layout_changed {
                report.layout_dirty.push(node_id);
                report.layout_changed = true;
            } else if fragment_changed {
                // The boxes stay, but the fragment transform and stacking order must sync.
                report.layout_dirty.push(node_id);
            }
            if first_line_changed {
                report.layout_dirty.push(node_id);
                report.layout_changed = true;
            }
            if !had_style {
                report.first_styled = true;
            } else if construct_changed {
                report.construct_changed = true;
            }
            if counters_changed {
                report.counters_changed = true;
            }
            if paint_changed {
                report.paint_changed = true;
            }
            if fixed_bg_changed {
                report.background_attachment_changed = true;
            }
            if is_restyled_item && !self.first_styles {
                let old_primary = old_styles.get_primary().cloned();
                report.restyled_items.push((node_id, old_primary));
            }
            if visible_change && !(self.first_styles && !had_style) {
                report.replaced_styles.push((node_id, old_styles));
            }
        });
    }

    fn needs_postorder_traversal() -> bool {
        false
    }

    fn process_postorder(
        &self,
        _context: &mut style::context::StyleContext<WaveNode<'a>>,
        _node: WaveNode<'a>,
    ) {
        unreachable!("postorder traversal is disabled")
    }

    fn shared_context(&self) -> &SharedStyleContext<'_> {
        &self.shared
    }
}

/// Nesting depth past which the recursive Stylo invalidation walks are skipped for a full
/// restyle. Matches the parser's 512-level cap.
const MAX_INVALIDATION_WALK_DEPTH: usize = 512;

/// Whether the tree nests deeper than `limit`, walked iteratively so the check cannot overflow and
/// stopping at the first branch past the limit.
fn tree_exceeds_depth(doc: &Document, limit: usize) -> bool {
    let mut stack = vec![(doc.root(), 0usize)];
    while let Some((node, depth)) = stack.pop() {
        if depth > limit {
            return true;
        }
        let Some(links) = doc.links(node) else {
            continue;
        };
        if let Some(shadow) = doc.element(node).and_then(|el| el.shadow_root()) {
            stack.push((shadow, depth + 1));
        }
        let mut child = links.first_child();
        while let Some(id) = child {
            stack.push((id, depth + 1));
            child = doc.links(id).and_then(|links| links.next_sibling);
        }
    }
    false
}

/// Whether Stylo's recursive walks over the whole tree could overflow the stack.
pub(crate) fn is_too_deep_to_invalidate(doc: &Document) -> bool {
    tree_exceeds_depth(doc, MAX_INVALIDATION_WALK_DEPTH)
}

/// Find what the changed elements restyle before the traversal starts. That goes from slot to slot,
/// so by the time it meets a change it may be past the slot of a sibling that depends on it.
fn handle_snapshots(shared: &SharedStyleContext<'_>) {
    let mut caches = SelectorCaches::default();
    // The guard the normal traversal gives its invalidation walks, so a deep tree stops safely.
    let stack_limit_checker =
        StackLimitChecker::new((STYLE_THREAD_STACK_SIZE_KB - STACK_SAFETY_MARGIN_KB) * 1024);
    for opaque in shared.snapshot_map.keys() {
        let id = u32::try_from(opaque.id()).ok().and_then(NodeId::from_raw);
        let Some(element) = id.and_then(|id| handle(id).as_element()) else {
            continue;
        };
        let data = element.mutate_data();
        if let Some(mut data) = data {
            data.invalidate_style_if_needed(
                element,
                shared,
                Some(&stack_limit_checker),
                &mut caches,
            );
        }
    }
}

fn document_element(doc: &Document) -> Option<NodeId> {
    let mut cur = doc.links(doc.root()).and_then(|links| links.first_child());
    while let Some(id) = cur {
        let links = doc.links(id)?;
        if links.kind == NodeKind::Element {
            return Some(id);
        }
        cur = links.next_sibling;
    }
    None
}

struct ThreadStateGuard;

impl ThreadStateGuard {
    fn enter_layout() -> Self {
        thread_state::enter(ThreadState::LAYOUT);
        Self
    }
}

impl Drop for ThreadStateGuard {
    fn drop(&mut self) {
        thread_state::exit(ThreadState::LAYOUT);
    }
}

pub(crate) fn flush_pending_inline_style(doc: &mut Document, node: NodeId) {
    let Some(el) = doc.element(node) else {
        return;
    };
    if el.flags & EL_HAS_STYLE_ATTR == 0 || el.inline_style().is_some() {
        return;
    }
    let pool = doc.attr_pool();
    let css = el
        .attrs(pool)
        .iter()
        .find(|attr| {
            attr.name.ns() == NamespaceId::None
                && *pool.names.name(attr.name) == local_name!("style")
        })
        .map(|attr| doc.strings.get(attr.value));
    let Some(css) = css else {
        return;
    };
    let (style, _) = cached_style_block(doc, css);
    if let Some(el) = doc.element_mut(node) {
        el.set_inline_style(Some(style));
    }
}

fn prepare_inline_styles(doc: &mut Document) {
    let rare = doc.rare_doc.as_mut();
    let unparsed = rare.map(|rare| std::mem::take(&mut rare.unparsed_styles));
    for node in unparsed.into_iter().flatten() {
        flush_pending_inline_style(doc, node);
    }
}

/// The elements that started or stopped to contain fixed boxes. Stylo takes some of these changes
/// for a repaint, but layout reads them to find the box that a fixed one is placed in.
fn changed_fixed_cbs(doc: &Document, replaced: &[(NodeId, ElementStyles)]) -> Vec<NodeId> {
    let is_changed = |(node, old): &&(NodeId, ElementStyles)| {
        old.get_primary().is_some_and(|old| {
            let is_cb = with_computed_style(doc, *node, |new| {
                if std::ptr::eq(old.get_box(), new.get_box())
                    && std::ptr::eq(old.get_effects(), new.get_effects())
                {
                    return None;
                }
                Some(establishes_fixed_cb(new))
            });
            match is_cb {
                Some(None) => false,
                Some(Some(new_cb)) => establishes_fixed_cb(old) != new_cb,
                None => establishes_fixed_cb(old),
            }
        })
    };
    replaced
        .iter()
        .filter(is_changed)
        .map(|&(node, _)| node)
        .collect()
}

type FontMetricsHook = fn(&Font, CSSPixelLength, QueryFontMetricsFlags) -> Option<FontMetrics>;

thread_local! {
    static FONT_METRICS_HOOK: std::cell::Cell<Option<FontMetricsHook>> =
        const { std::cell::Cell::new(None) };
}

/// Install the host's font metrics source for font-relative units and
/// `font-size-adjust: from-font`. Returning `None` keeps the fallback metrics.
pub fn set_font_metrics_hook(hook: FontMetricsHook) {
    FONT_METRICS_HOOK.with(|cell| cell.set(Some(hook)));
}

/// Query the host font metrics for a computed `font` struct.
pub fn query_font_metrics(
    font: &Font,
    base_size: CSSPixelLength,
    flags: QueryFontMetricsFlags,
) -> Option<FontMetrics> {
    FONT_METRICS_HOOK.with(|cell| cell.get().and_then(|hook| hook(font, base_size, flags)))
}

#[derive(Debug)]
pub(crate) struct WaveFontMetricsProvider;

impl FontMetricsProvider for WaveFontMetricsProvider {
    fn query_font_metrics(
        &self,
        _vertical: bool,
        font: &Font,
        base_size: CSSPixelLength,
        flags: QueryFontMetricsFlags,
    ) -> FontMetrics {
        if let Some(metrics) =
            FONT_METRICS_HOOK.with(|cell| cell.get().and_then(|hook| hook(font, base_size, flags)))
        {
            return metrics;
        }
        let px = base_size.px();
        let ahem = font.font_family.families.iter().any(|family| match family {
            SingleFontFamily::FamilyName(name) => {
                name.name.to_string().eq_ignore_ascii_case("Ahem")
            }
            SingleFontFamily::Generic(_) => false,
        });
        let (x_height, zero_advance) = if ahem {
            (px * 0.8, px)
        } else {
            (px * 0.5, px * 0.6)
        };
        FontMetrics {
            x_height: Some(Length::new(x_height)),
            zero_advance_measure: Some(Length::new(zero_advance)),
            cap_height: Some(Length::new(px * 0.7)),
            ic_width: Some(Length::new(px)),
            ascent: Length::new(px * 0.8),
            line_height: None,
            script_percent_scale_down: None,
            script_script_percent_scale_down: None,
        }
    }

    fn base_size_for_generic(&self, generic: GenericFontFamily) -> Length {
        let px = match generic {
            GenericFontFamily::Monospace => 13.0,
            _ => 16.0,
        };
        Length::new(px)
    }
}

/// Build the shared Stylo context for a document with the given guards and snapshots.
fn shared_style_context<'a>(
    doc: &'a Document,
    guards: StylesheetGuards<'a>,
    snapshots: &'a SnapshotMap,
    now: f64,
    traversal_flags: TraversalFlags,
) -> SharedStyleContext<'a> {
    SharedStyleContext {
        stylist: doc.stylist(),
        visited_styles_enabled: false,
        options: GLOBAL_STYLE_DATA.options.clone(),
        guards,
        current_time_for_animations: now,
        traversal_flags,
        snapshot_map: snapshots,
        animations: doc.animations().clone(),
        registered_speculative_painters: &NO_PAINTERS,
    }
}

/// Resolve computed styles for the document element subtree and shadow roots.
pub fn resolve_styles(doc: &mut Document) {
    resolve_styles_at(doc, 0.0);
}

/// Resolve computed styles at `now`, the timeline time for animations.
pub fn resolve_styles_at(doc: &mut Document, now: f64) {
    resolve_styles_inner(doc, now, true);
}

/// Resolve the styles of subtrees that layout just unlocked, leaving the animation timeline at the
/// time of the last full pass. The next pass at the real time advances their animations.
pub fn resolve_unlocked_styles(doc: &mut Document) {
    resolve_styles_inner(doc, 0.0, false);
}

#[cfg_attr(hotpath_wasm, hotpath::measure)]
fn resolve_styles_inner(doc: &mut Document, now: f64, advance_animations: bool) {
    crate::init_style_prefs();
    let _thread_guard = ThreadStateGuard::enter_layout();
    let _auto_dir_guard = AutoDirCacheGuard::enter();
    let _hint_cache_guard = HintCacheGuard::enter(doc);
    let _report_guard = RestyleReportGuard::enter();
    crate::size_containers::begin_traversal();
    prepare_inline_styles(doc);
    let root_id = document_element(doc);
    let child_changes = doc.hold_child_changes();
    let has_child_changes = !child_changes.is_empty();
    let prior_damage = doc.take_damage();
    let preserve_damage = doc.take_preserve_damage();
    let mut full_restyle = doc.full_restyle_needed;
    let rare = doc.rare_doc.as_mut();
    let has_new_shadow_rules =
        rare.is_some_and(|rare| std::mem::take(&mut rare.has_new_shadow_rules));
    let had_dirty_styles = root_id.is_some_and(|id| {
        doc.links(id).is_some_and(|links| {
            links.flags()
                & (NODE_STYLE_DIRTY | NODE_STYLE_DESCENDANT_DIRTY | crate::NODE_STYLE_SUBTREE_DIRTY)
                != 0
        })
    });
    let animation_only =
        prior_damage.is_empty() && !preserve_damage && !full_restyle && !had_dirty_styles;
    let sets = doc.animations().sets.clone();
    if advance_animations {
        let mut sets = sets.write();
        for (key, set) in sets.iter_mut() {
            let raw = key.node.id();
            let node_id = u32::try_from(raw).ok().and_then(NodeId::from_raw);
            let live = node_id.filter(|id| doc.links(*id).is_some() && doc.is_in_document(*id));
            let Some(node_id) = live else {
                set.animations.clear();
                set.transitions.clear();
                continue;
            };
            if set.needs_animation_ticks() {
                if let Some(data) = doc.stylo_data(node_id) {
                    data.borrow_mut().hint.insert(RestyleHint::RESTYLE_SELF);
                }
                doc.mark_node_dirty(node_id, true, false);
            }
            for animation in set.animations.iter_mut() {
                if animation.state == AnimationState::Pending && animation.started_at <= now {
                    animation.state = AnimationState::Running;
                }
                animation.iterate_if_necessary(now);
                if animation.state == AnimationState::Running && animation.has_ended(now) {
                    animation.state = AnimationState::Finished;
                }
            }
            for transition in set.transitions.iter_mut() {
                if transition.state == AnimationState::Pending && transition.start_time <= now {
                    transition.state = AnimationState::Running;
                }
                if transition.state == AnimationState::Running && transition.has_ended(now) {
                    transition.state = AnimationState::Finished;
                }
            }
        }
    }
    let mut dirty_elements = Vec::new();
    if full_restyle {
        doc.clear_style_dirty();
    } else {
        dirty_elements = doc.collect_style_dirty_elements();
        for &id in &dirty_elements {
            if let Some(data) = doc.stylo_data(id) {
                data.borrow_mut().hint.insert(RestyleHint::RESTYLE_SELF);
            }
        }
    }
    let root_dirty = root_id.is_some_and(|id| {
        doc.links(id).is_some_and(|links| {
            links.flags()
                & (NODE_STYLE_DIRTY | NODE_STYLE_DESCENDANT_DIRTY | crate::NODE_STYLE_SUBTREE_DIRTY)
                != 0
        })
    });
    let mut should_traverse =
        root_id.is_some() && (full_restyle || !dirty_elements.is_empty() || root_dirty);
    // Snapshot handling starts after the stylist flush so any stylesheet step added at the
    // top of this function is included, and stays self-contained from take to finish.
    let style_snapshots = if let Some(root_id) = root_id {
        let invalidations = {
            let guard = doc.shared_lock.read();
            let guards = StylesheetGuards::same(&guard);
            doc.stylist.flush(&guards)
        };
        let style_snapshots = doc.take_style_snapshots();
        // Only the walk for changed rules has no stack guard of its own. It reads the whole page,
        // so the depth check adds no walk to a change that has none.
        let deep_tree =
            !full_restyle && !invalidations.is_empty() && is_too_deep_to_invalidate(doc);
        if deep_tree {
            full_restyle = true;
            doc.full_restyle_needed = true;
            should_traverse = true;
        }
        // A sheet that arrives after the page has styles restyles all of it, and then nothing needs
        // to look for the elements that its rules can match.
        let has_restyled_rules = !full_restyle && !invalidations.is_empty() && {
            let doc_ref: &Document = doc;
            with_doc(doc_ref, |scope| {
                invalidations.process_style(scope.node(root_id), style_snapshots.as_deref())
            })
        };
        if has_restyled_rules {
            should_traverse = true;
            // Stylo marks the way from the root element down, and `clear_style_dirty` starts at the
            // document. A mark that stays would keep a later change from being noticed.
            doc.set_node_flags(doc.root(), NODE_STYLE_DESCENDANT_DIRTY);
        }
        if let Some(snapshots) = style_snapshots.as_deref() {
            doc.invalidate_relative_selectors(snapshots);
        }
        let root_dirty_after = doc.links(root_id).is_some_and(|links| {
            links.flags()
                & (NODE_STYLE_DIRTY | NODE_STYLE_DESCENDANT_DIRTY | crate::NODE_STYLE_SUBTREE_DIRTY)
                != 0
        }) || doc
            .stylo_data(root_id)
            .is_some_and(|data| !data.borrow().hint.is_empty());
        should_traverse |= root_dirty_after;
        style_snapshots
    } else {
        doc.take_style_snapshots()
    };
    let empty_snapshots = SnapshotMap::new();
    let shared_snapshots = style_snapshots.as_deref().unwrap_or(&empty_snapshots);
    let first_styles = should_traverse && !doc.styled_once();
    if first_styles {
        doc.set_styled_once();
        RESTYLE_REPORT.with(|report| report.borrow_mut().all_new = true);
    }
    let mut may_change_fixed_cb = false;
    if should_traverse {
        let root_id = root_id.expect("root id checked above");
        // All `&mut Document` mutations are complete; derive the shared pointer strictly
        // from `&*doc` for the immutable Stylo traversal so Stacked/Tree Borrows hold.
        let doc_ref: &Document = doc;
        may_change_fixed_cb = with_doc(doc_ref, |_| {
            let guard = doc_ref.shared_lock.read();
            let guards = StylesheetGuards::same(&guard);
            let root = handle(root_id);
            if full_restyle {
                if let Some(data) = doc_ref.stylo_data(root_id) {
                    data.borrow_mut()
                        .hint
                        .insert(RestyleHint::restyle_subtree());
                }
            }
            let shared = shared_style_context(
                doc_ref,
                guards,
                shared_snapshots,
                now,
                if full_restyle || has_new_shadow_rules {
                    TraversalFlags::ForCSSRuleChanges
                } else {
                    TraversalFlags::empty()
                },
            );
            if doc_ref.has_shadow_roots() {
                handle_snapshots(&shared);
            }
            let recalc = RecalcStyle {
                shared,
                tracks_markers: doc_ref.has_marker_styles()
                    || doc_ref.may_have_pseudo_rules(&PseudoElement::Marker),
                has_last_indexes: doc_ref
                    .rare_doc
                    .as_deref()
                    .is_some_and(|rare| !rare.last_indexes.is_empty()),
                may_change_fixed_cb: std::sync::atomic::AtomicBool::new(false),
                first_styles,
            };
            let token =
                <RecalcStyle<'_> as DomTraversal<WaveNode<'_>>>::pre_traverse(root, &recalc.shared);
            if token.should_traverse() {
                traverse_dom(&recalc, token, None);
            }
            recalc.may_change_fixed_cb.into_inner()
        });
    }
    doc.finish_style_snapshots(style_snapshots);
    let last_indexes =
        RESTYLE_REPORT.with(|report| std::mem::take(&mut report.borrow_mut().last_indexes));
    doc.note_last_indexes(last_indexes);
    let markers = restyle_markers(doc);
    RESTYLE_REPORT.with(|report| {
        let mut report = report.borrow_mut();
        for &(item, damage) in &markers {
            report.paint_changed = true;
            if damage.contains(Damage::LAYOUT) {
                report.layout_dirty.push(item);
                report.layout_changed = true;
            }
            if damage.contains(Damage::CONSTRUCT_BOX) {
                report.construct_changed = true;
            }
        }
    });
    doc.note_restyled_markers(markers);
    let (replaced, all_new) = RESTYLE_REPORT.with(|report| {
        let mut report = report.borrow_mut();
        (
            std::mem::take(&mut report.replaced_styles),
            std::mem::take(&mut report.all_new),
        )
    });
    let fixed_cbs = if may_change_fixed_cb {
        changed_fixed_cbs(doc, &replaced)
    } else {
        Vec::new()
    };
    doc.note_replaced_styles(replaced, all_new);
    let restyled =
        RESTYLE_REPORT.with(|report| std::mem::take(&mut report.borrow_mut().layout_dirty));
    let had_restyled = !restyled.is_empty();
    for id in restyled {
        doc.mark_layout_dirty(id);
    }
    let (any_layout, first_styled, construct_flag, any_counters, any_paint, bg_changed) =
        RESTYLE_REPORT.with(|report| {
            let mut report = report.borrow_mut();
            (
                std::mem::take(&mut report.layout_changed),
                std::mem::take(&mut report.first_styled),
                std::mem::take(&mut report.construct_changed),
                std::mem::take(&mut report.counters_changed),
                std::mem::take(&mut report.paint_changed),
                std::mem::take(&mut report.background_attachment_changed),
            )
        });
    // Overflow-only restyles keep layout dirty so wave-layout syncs the fragment style;
    // clearing here would drop that sync before layout runs.
    let is_unchanged = !any_layout && !had_restyled && !has_child_changes;
    let needs_no_layout = should_traverse && !preserve_damage && is_unchanged;
    // The layout finds the new elements in the lists of children that changed, and looks whether
    // there are any others.
    let has_unknown_elements = first_styled && !has_child_changes;
    let any_construct = construct_flag || has_unknown_elements;
    doc.finish_container_traversal();
    {
        let mut sets = sets.write();
        for set in sets.values_mut() {
            set.clear_canceled_animations();
            for animation in set.animations.iter_mut() {
                animation.is_new = false;
            }
            for transition in set.transitions.iter_mut() {
                transition.is_new = false;
            }
        }
        let mut finished = Vec::new();
        sets.retain(|key, state| {
            let keep = !state.is_empty();
            if !keep {
                finished.push(key.node);
            }
            keep
        });
        for node in finished {
            if sets.keys().any(|key| key.node == node) {
                continue;
            }
            let id = u32::try_from(node.id()).ok().and_then(NodeId::from_raw);
            if let Some(el) = id.and_then(|id| doc.element(id)) {
                el.clear_may_have_animations();
            }
        }
    }
    // Stylo keeps unreferenced rule nodes, and their declarations, until asked to free them. The
    // traversal dropped its caches above and every other holder has a counted reference.
    doc.stylist.rule_tree().maybe_gc();
    if should_traverse {
        // The traversal flags the elements it visits but not the document node, where clearing
        // starts. A flag left behind would hide the next change below it.
        let document = doc.root();
        doc.set_node_flags(document, NODE_STYLE_DESCENDANT_DIRTY);
    }
    if needs_no_layout {
        doc.clear_all_dirty();
    } else {
        doc.clear_style_dirty();
    }
    doc.full_restyle_needed = false;
    let mut remaining = prior_damage;
    remaining.remove(Damage::STYLE);
    if should_traverse && !preserve_damage {
        remaining.remove(Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::COUNTERS | Damage::SLOTS);
    }
    if !animation_only {
        if any_construct {
            remaining.insert(Damage::CONSTRUCT_BOX);
        }
        if any_layout {
            remaining.insert(Damage::LAYOUT);
        }
        if any_counters {
            remaining.insert(Damage::COUNTERS);
        }
        if any_paint {
            remaining.insert(Damage::PAINT);
        }
    }
    doc.set_background_attachment_changed(bg_changed);
    if !fixed_cbs.is_empty() {
        remaining.insert(Damage::LAYOUT);
    }
    for node in fixed_cbs {
        doc.mark_layout_dirty(node);
    }
    doc.damage.insert(remaining);
    doc.settle_child_changes(child_changes, any_construct || any_counters);
}

/// Return the resolved computed style for `node`.
#[inline]
pub fn computed_style(doc: &Document, node: NodeId) -> Option<ServoArc<ComputedValues>> {
    doc.stylo_data(node)?.borrow().styles.get_primary().cloned()
}

/// Inspect the resolved computed style for `node` without cloning its `Arc`.
#[inline]
pub fn with_computed_style<R>(
    doc: &Document,
    node: NodeId,
    f: impl FnOnce(&ComputedValues) -> R,
) -> Option<R> {
    let data = doc.stylo_data(node)?.borrow();
    let style = data.styles.get_primary()?;
    Some(f(style))
}

/// Parse a selector list for DOM queries.
pub fn try_parse_selector_list(doc: &Document, selector: &str) -> Result<SelectorList, String> {
    let Some(rare) = doc.rare_doc.as_deref() else {
        return parse_selector_list(doc, selector);
    };
    if let Some(found) = rare.selector_cache.borrow().get(selector) {
        return Ok(found.clone());
    }
    let parsed = parse_selector_list(doc, selector)?;
    let mut cache = rare.selector_cache.borrow_mut();
    if cache.len() < SELECTOR_CACHE_CAP {
        cache.insert(Arc::from(selector), parsed.clone());
    }
    Ok(parsed)
}

const SELECTOR_CACHE_CAP: usize = 256;

fn parse_selector_list(doc: &Document, selector: &str) -> Result<SelectorList, String> {
    SelectorParser::parse_author_origin_no_namespace(selector, &doc.url_extra_data)
        .map_err(|_| "the selector could not be parsed".to_owned())
}

/// Parse a selector list against an explicit namespace map.
pub fn try_parse_selector_list_with_namespaces(
    doc: &Document,
    input: &str,
    default_namespace: Option<&str>,
    prefixes: &[(String, String)],
) -> Result<SelectorList, String> {
    use cssparser::Parser as CssParser;
    use selectors::parser::ParseRelative;
    use style::stylesheets::{Namespaces, Origin};
    use style::{Namespace, Prefix};
    let mut namespaces = Namespaces {
        default: default_namespace.map(Namespace::from),
        ..Default::default()
    };
    for (prefix, url) in prefixes {
        namespaces
            .prefixes
            .insert(Prefix::from(prefix.as_str()), Namespace::from(url.as_str()));
    }
    let parser = SelectorParser {
        stylesheet_origin: Origin::Author,
        namespaces: &namespaces,
        url_data: &doc.url_extra_data,
        for_supports_rule: false,
    };
    SelectorList::parse(&parser, &mut CssParser::new(input), ParseRelative::No)
        .map_err(|_| "the selector could not be parsed".to_owned())
}

struct QueryIdScratchGuard {
    prev_active: bool,
    prev_used: usize,
    prev_overflow: usize,
}

impl QueryIdScratchGuard {
    fn enter() -> Self {
        QUERY_ID_SCRATCH.with(|scratch| {
            let prev_active = scratch.active.replace(true);
            let prev_used = scratch.used.get();
            let prev_overflow = scratch.overflow_len.get();
            Self {
                prev_active,
                prev_used,
                prev_overflow,
            }
        })
    }
}

impl Drop for QueryIdScratchGuard {
    fn drop(&mut self) {
        QUERY_ID_SCRATCH.with(|scratch| {
            scratch.active.set(self.prev_active);
            scratch.used.set(self.prev_used);
            if scratch.overflow_len.get() > self.prev_overflow {
                scratch.overflow.borrow_mut().truncate(self.prev_overflow);
                scratch.overflow_len.set(self.prev_overflow);
            }
        });
    }
}

// SAFETY: Caller must be inside an active `QueryIdScratchGuard` that outlives `'a`.
#[allow(unsafe_code)]
unsafe fn store_query_id_slice<'a>(nodes: &[WaveNode<'static>]) -> &'a [WaveNode<'static>] {
    if nodes.is_empty() {
        return &[];
    }
    let ptr: *const [WaveNode<'static>] = QUERY_ID_SCRATCH.with(|scratch| {
        debug_assert!(scratch.active.get());
        let start = scratch.used.get();
        let end = start + nodes.len();
        if end <= INLINE_ID_SCRATCH {
            // SAFETY: `inline` is one UnsafeCell over the whole array, so `base` covers
            // every slot; `start..end` is written once per guard scope and disjoint.
            unsafe {
                let base = scratch
                    .inline
                    .get()
                    .cast::<MaybeUninit<WaveNode<'static>>>();
                for (offset, &node) in nodes.iter().enumerate() {
                    base.add(start + offset).write(MaybeUninit::new(node));
                }
                scratch.used.set(end);
                std::ptr::slice_from_raw_parts(
                    base.add(start).cast::<WaveNode<'static>>(),
                    nodes.len(),
                )
            }
        } else {
            let boxed: Box<[WaveNode<'static>]> = nodes.into();
            let raw = std::ptr::from_ref::<[WaveNode<'static>]>(&*boxed);
            scratch.overflow.borrow_mut().push(boxed);
            scratch.overflow_len.set(scratch.overflow_len.get() + 1);
            raw
        }
    });
    // SAFETY: `QueryIdScratchGuard` keeps inline slots and overflow boxes alive for `'a`.
    unsafe { &*ptr }
}

// Stylo's `get_id` treats `[id=...]` as an ID lookup without checking `i` flags, empty
// values, or foreign-element attribute name folding; fall back to walking for those.
fn selector_allows_id_index(doc: &Document, selector_list: &SelectorList) -> bool {
    let [selector] = selector_list.slice() else {
        return false;
    };
    if doc.is_quirks_mode() {
        return false;
    }
    if doc.scripting()
        && doc
            .rare_doc
            .as_deref()
            .is_some_and(|rare| !rare.template_owners.is_empty())
    {
        return false;
    }
    !selector.iter_raw_match_order().any(|component| {
        matches!(
            component,
            Component::AttributeInNoNamespace {
                local_name,
                operator: AttrSelectorOperator::Equal,
                case_sensitivity,
                value,
                ..
            } if local_name.0 == local_name!("id")
                && (value.0.is_empty()
                    || matches!(case_sensitivity, ParsedCaseSensitivity::AsciiCaseInsensitive)
                    || !doc.is_xml())
        )
    })
}

fn run_query_with_list<'a, Q: SelectorQuery<WaveNode<'a>>>(
    doc: &'a Document,
    scope: NodeId,
    selector_list: &SelectorList,
    results: &mut Q::Output,
) {
    with_doc(doc, |_| {
        let _query_guard = CellGuard::enter(&QUERY_TEMPLATE_CONTENTS, true);
        let _light_guard = CellGuard::enter(&QUERY_LIGHT_TREE, true);
        let _id_guard =
            selector_allows_id_index(doc, selector_list).then(QueryIdScratchGuard::enter);
        let root = handle(scope);
        stylo_query_selector::<WaveNode<'a>, Q>(
            root,
            selector_list,
            results,
            MayUseInvalidation::Yes,
        );
    });
}

fn plain_id_selector(selector: &str) -> Option<&str> {
    selector.strip_prefix('#').filter(|&id| is_plain_ident(id))
}

/// The id of a lone `#id` selector, the shape Stylo's single-component fast path takes; a type,
/// default namespace or second selector needs the matcher, so those keep the walk.
fn single_id_selector(selector_list: &SelectorList) -> Option<&AtomIdent> {
    let [selector] = selector_list.slice() else {
        return None;
    };
    if selector.len() != 1 {
        return None;
    }
    match selector.iter().next()? {
        Component::ID(id) => Some(id),
        _ => None,
    }
}

/// Query the first element under `scope` matching `selector_list`.
pub fn query_selector_in_raw(
    doc: &Document,
    scope: NodeId,
    selector_list: &SelectorList,
) -> Option<NodeId> {
    if scope == doc.root() {
        let id = single_id_selector(selector_list);
        if let Some(found) = id.and_then(|id| doc.query_first_by_id(&id.0)) {
            return found;
        }
    }
    let mut results: Option<WaveNode<'_>> = None;
    run_query_with_list::<QueryFirst>(doc, scope, selector_list, &mut results);
    results.map(|node| node.node_id())
}

/// Query every element under `scope` matching `selector_list`, in tree order.
pub fn query_selector_all_in_raw(
    doc: &Document,
    scope: NodeId,
    selector_list: &SelectorList,
) -> Vec<NodeId> {
    let mut results: QuerySelectorAllResult<WaveNode<'_>> = Default::default();
    run_query_with_list::<QueryAll>(doc, scope, selector_list, &mut results);
    results.into_iter().map(|node| node.node_id()).collect()
}

/// Query the first element under `scope` matching `selector_str`.
pub fn query_selector(
    doc: &Document,
    scope: NodeId,
    selector_str: &str,
) -> Result<Option<NodeId>, String> {
    if scope == doc.root() {
        let id = plain_id_selector(selector_str);
        if let Some(found) = id.and_then(|id| doc.query_first_by_id(id)) {
            return Ok(found);
        }
    }
    if let Some(query) = SimpleQuery::parse(doc, selector_str) {
        return Ok(query.first(doc, scope));
    }
    let selector_list = try_parse_selector_list(doc, selector_str)?;
    Ok(query_selector_in_raw(doc, scope, &selector_list))
}

/// Query every element under `scope` matching `selector_str`, in tree order.
pub fn query_selector_all(
    doc: &Document,
    scope: NodeId,
    selector_str: &str,
) -> Result<Vec<NodeId>, String> {
    if let Some(query) = SimpleQuery::parse(doc, selector_str) {
        return Ok(query.all(doc, scope));
    }
    let selector_list = try_parse_selector_list(doc, selector_str)?;
    Ok(query_selector_all_in_raw(doc, scope, &selector_list))
}

/// Whether `node` matches `selector_list`.
pub fn matches_selector_raw(doc: &Document, node: NodeId, selector_list: &SelectorList) -> bool {
    if doc.element(node).is_none() {
        return false;
    }
    with_doc(doc, |scope| {
        let node = scope.node(node);
        element_matches(&node, selector_list, doc.quirks_mode())
    })
}

/// Whether `node` matches `selector_str`.
pub fn matches_selector(doc: &Document, node: NodeId, selector_str: &str) -> Result<bool, String> {
    let selector_list = try_parse_selector_list(doc, selector_str)?;
    Ok(matches_selector_raw(doc, node, &selector_list))
}

/// Find the closest matching element at or above `node`.
pub fn closest_raw(doc: &Document, node: NodeId, selector_list: &SelectorList) -> Option<NodeId> {
    doc.element(node)?;
    with_doc(doc, |scope| {
        let node = scope.node(node);
        element_closest(node, selector_list, doc.quirks_mode()).map(|matched| matched.node_id())
    })
}

/// Resolve `node`'s own rules with `parent` as its inheritance parent. Used for inline content
/// of a `::first-line`, which inherits from the pseudo-element, not from its DOM parent.
pub fn style_with_parent(
    doc: &Document,
    node: NodeId,
    parent: &ServoArc<ComputedValues>,
    layout_parent: Option<&ServoArc<ComputedValues>>,
) -> Option<ServoArc<ComputedValues>> {
    with_style_context(doc, node, |context| {
        let element = handle(node);
        context.thread_local.bloom_filter.rebuild(element);
        context.thread_local.current_dom_depth = context.thread_local.bloom_filter.matching_depth();
        let primary = style::style_resolver::StyleResolverForElement::new(
            element,
            context,
            RuleInclusion::All,
            style::style_resolver::PseudoElementResolution::IfApplicable,
        )
        .resolve_primary_style(Some(parent), layout_parent);
        primary.style.0
    })
}

/// Compute the style of an undisplayed element without storing it.
pub fn resolve_undisplayed_style(doc: &Document, node: NodeId) -> Option<ServoArc<ComputedValues>> {
    with_style_context(doc, node, |context| {
        let styles = resolve_style(context, handle(node), RuleInclusion::All, None, None);
        styles.primary().clone()
    })
}

/// Run `resolve` with the Stylo context for a connected element in `doc`.
fn with_style_context<R>(
    doc: &Document,
    node: NodeId,
    resolve: impl FnOnce(&mut StyleContext<'_, WaveNode<'_>>) -> R,
) -> Option<R> {
    crate::init_style_prefs();
    if doc.element(node).is_none() || !doc.is_in_document(node) {
        return None;
    }
    let _thread_guard = ThreadStateGuard::enter_layout();
    Some(with_doc(doc, |_| {
        let guard = doc.shared_lock.read();
        let guards = StylesheetGuards::same(&guard);
        let empty_snapshots = SnapshotMap::new();
        let snapshots = doc.style_snapshots.as_deref().unwrap_or(&empty_snapshots);
        let shared = shared_style_context(doc, guards, snapshots, 0.0, TraversalFlags::empty());
        let mut thread_local = ThreadLocalStyleContext::new();
        let mut context = StyleContext {
            shared: &shared,
            thread_local: &mut thread_local,
        };
        resolve(&mut context)
    }))
}

/// Gecko's `inherit_relative_selector_search_direction`.
fn inherited_search_direction(element: WaveNode<'_>) -> ElementSelectorFlags {
    use selectors::Element as _;

    let direction = |candidate: Option<WaveNode<'_>>, mask: ElementSelectorFlags| {
        candidate.map_or_else(ElementSelectorFlags::empty, |candidate| {
            candidate.relative_selector_search_direction() & mask
        })
    };
    direction(
        selectors::Element::parent_element(&element),
        ElementSelectorFlags::RELATIVE_SELECTOR_SEARCH_DIRECTION_ANCESTOR,
    ) | direction(
        element.prev_sibling_element(),
        ElementSelectorFlags::RELATIVE_SELECTOR_SEARCH_DIRECTION_ANCESTOR_SIBLING,
    )
}

/// The `::selection` style that rules give to one element, and which colours they set. The style
/// alone does not tell, as it has values for all properties.
pub struct HighlightStyle {
    pub style: ServoArc<ComputedValues>,
    pub sets_background: bool,
    pub sets_color: bool,
}

impl Document {
    /// The `::selection` style of `node` itself. What it does not set comes from the one of its
    /// parent, and not from `node` as it does for other pseudo-elements.
    pub fn highlight_style(&self, node: NodeId) -> Option<HighlightStyle> {
        let style = self.probe_pseudo_style(node, PseudoElement::Selection)?;
        let guard = self.shared_lock.read();
        let rules = style.rules.as_ref()?;
        let sets = |wanted: LonghandId| {
            let mut sources = rules
                .self_and_ancestors()
                .filter_map(|rule| rule.style_source());
            sources.any(|source| {
                let mut declarations = source.read(&guard).declarations().iter();
                declarations.any(|declaration| {
                    matches!(declaration.id(), PropertyDeclarationId::Longhand(id) if id == wanted)
                })
            })
        };
        let sets_background = sets(LonghandId::BackgroundColor);
        let sets_color = sets(LonghandId::Color);
        Some(HighlightStyle {
            style,
            sets_background,
            sets_color,
        })
    }

    /// Whether the user agent style sheet gives `node` a block start or end margin.
    pub fn has_default_margin(&self, node: NodeId, end: bool) -> bool {
        let Some(el) = self.element(node) else {
            return false;
        };
        if !el.ns().is_html() {
            return false;
        }
        let name = &**self.tag_name(el);
        let listed = if end {
            matches!(name, "p" | "pre" | "listing" | "xmp")
        } else {
            matches!(
                name,
                "p" | "h1"
                    | "h2"
                    | "h3"
                    | "h4"
                    | "h5"
                    | "h6"
                    | "blockquote"
                    | "ul"
                    | "ol"
                    | "dl"
                    | "menu"
                    | "dir"
                    | "pre"
                    | "listing"
                    | "xmp"
            )
        };
        if !listed {
            return false;
        }
        let Some(style) = computed_style(self, node) else {
            return false;
        };
        let Some(rules) = style.rules.as_ref() else {
            return false;
        };
        let guard = self.shared_lock.read();
        for rule in rules.self_and_ancestors() {
            let Some(source) = rule.style_source() else {
                continue;
            };
            let declares = source.read(&guard).declarations().iter().any(|decl| {
                let PropertyDeclarationId::Longhand(id) = decl.id() else {
                    return false;
                };
                let side = if end {
                    matches!(id, LonghandId::MarginBottom | LonghandId::MarginBlockEnd)
                } else {
                    matches!(id, LonghandId::MarginTop | LonghandId::MarginBlockStart)
                };
                side && decl.get_css_wide_keyword() != Some(CSSWideKeyword::Revert)
            });
            if declares {
                return rule.cascade_level().origin() == CascadeOrigin::UA;
            }
        }
        false
    }

    /// Whether the page itself gives `node` a border or a background. A form control does not look
    /// native any more then, even where the values are the ones of the user agent style sheet.
    pub fn has_page_look(&self, node: NodeId) -> bool {
        computed_style(self, node).is_some_and(|style| self.style_has_page_look(&style))
    }

    /// Like `has_page_look`, for the computed style of a pseudo-element.
    pub fn style_has_page_look(&self, style: &ComputedValues) -> bool {
        let guard = self.shared_lock.read();
        let rules = style.rules.as_ref().map(|rules| rules.self_and_ancestors());
        rules.into_iter().flatten().any(|rule| {
            rule.cascade_level().origin().origin() == style::stylesheets::Origin::Author
                && rule.style_source().is_some_and(|source| {
                    let mut declarations = source.read(&guard).declarations().iter();
                    declarations.any(|declaration| {
                        let is_look = matches!(declaration.id(), PropertyDeclarationId::Longhand(id)
                            if id.name().starts_with("border-") || id.name().starts_with("background-"));
                        is_look && declaration.get_css_wide_keyword() != Some(CSSWideKeyword::Revert)
                    })
                })
        })
    }

    /// The shadow root or document whose styles give `node`, or its `pseudo`, its `property`. Names
    /// in a value belong to the tree of the declaration, which computed values do not keep.
    pub fn declaring_tree(
        &self,
        node: NodeId,
        pseudo: Option<PseudoElement>,
        property: LonghandId,
    ) -> NodeId {
        with_doc(self, |scope| {
            let own =
                pseudo.and_then(|pseudo| Some((node, self.probe_pseudo_style(node, pseudo)?)));
            let elements = std::iter::successors(Some(node), |&id| flat_parent_element(self, id));
            let inherited = elements.filter_map(|id| Some((id, computed_style(self, id)?)));
            let shadow = own.into_iter().chain(inherited).find_map(|(id, style)| {
                let level = self.declaring_level(&style, property)?;
                Some(level.get_shadow_root_for_scoped(scope.node(id)))
            });
            shadow.flatten().map_or(self.root, |root| root.node_id())
        })
    }

    /// The cascade level that `style` has its `property` from, or `None` if it inherits the value.
    /// A rule is in the tree once for its important declarations and once for the others.
    fn declaring_level(
        &self,
        style: &ComputedValues,
        property: LonghandId,
    ) -> Option<CascadeLevel> {
        let guard = self.shared_lock.read();
        let id = PropertyDeclarationId::Longhand(property);
        for rule in style.rules.as_ref()?.self_and_ancestors() {
            let source = rule.style_source();
            let declared = source.and_then(|source| source.read(&guard).get(id));
            let declared = declared.filter(|&(_, importance)| importance == rule.importance());
            let Some((declaration, _)) = declared else {
                continue;
            };
            match declaration.get_css_wide_keyword() {
                None | Some(CSSWideKeyword::Initial) => return Some(rule.cascade_level()),
                Some(CSSWideKeyword::Inherit | CSSWideKeyword::Unset) => return None,
                Some(_) => {} // A form of `revert` leaves the value to a weaker rule.
            }
        }
        None
    }

    /// Whether the document has any relative selector to invalidate.
    pub(crate) fn has_relative_selectors(&self) -> bool {
        self.has_shadow_roots()
            || self
                .stylist
                .iter_origins()
                .any(|(data, _)| data.has_relative_selectors())
    }

    fn relative_selector_mutation_target(&self, node_id: NodeId) -> Option<WaveNode<'_>> {
        if !self.has_relative_selectors() || self.element(node_id).is_none() {
            return None;
        }
        Some(handle(node_id))
    }

    fn mutation_invalidator<'a>(
        &'a self,
        element: WaveNode<'a>,
        sibling_traversal_map: SiblingTraversalMap<WaveNode<'a>>,
    ) -> RelativeSelectorInvalidator<'a, 'a, WaveNode<'a>> {
        RelativeSelectorInvalidator {
            element,
            quirks_mode: self.stylist.quirks_mode(),
            snapshots: None,
            invalidated: |anchor, result| {
                if result.has_invalidated_self()
                    || result.has_invalidated_descendants()
                    || result.has_invalidated_siblings()
                {
                    anchor.mark_ancestors_dirty();
                }
            },
            sibling_traversal_map,
        }
    }

    fn invalidate_relative_selectors_for_sibling_side_effects<'a>(
        &'a self,
        prev: WaveNode<'a>,
        next: WaveNode<'a>,
    ) {
        use selectors::Element as _;

        let prev_map = SiblingTraversalMap::new(prev, prev.prev_sibling_element(), Some(next));
        self.mutation_invalidator(prev, prev_map)
            .invalidate_relative_selectors_for_dom_mutation(
                false,
                &self.stylist,
                ElementSelectorFlags::empty(),
                DomMutationOperation::SideEffectPrevSibling,
            );
        let next_map = SiblingTraversalMap::new(next, Some(prev), next.next_sibling_element());
        self.mutation_invalidator(next, next_map)
            .invalidate_relative_selectors_for_dom_mutation(
                false,
                &self.stylist,
                ElementSelectorFlags::empty(),
                DomMutationOperation::SideEffectNextSibling,
            );
    }

    /// Invalidate `:has()` anchors before a node is unlinked.
    pub(crate) fn invalidate_relative_selectors_for_removal(&self, node_id: NodeId) {
        use selectors::Element as _;

        with_doc(self, |_| {
            let Some(element) = self.relative_selector_mutation_target(node_id) else {
                return;
            };
            let search_direction = element.relative_selector_search_direction();
            if search_direction.is_empty() {
                return;
            }
            let (prev, next) = (
                element.prev_sibling_element(),
                element.next_sibling_element(),
            );
            if let (Some(_), Some(_)) = (prev, next) {
                if let Some(parent) = selectors::Element::parent_element(&element) {
                    let parent_flags = parent
                        .element()
                        .map_or_else(ElementSelectorFlags::empty, |el| el.selector_flags());
                    if parent_flags.intersects(
                        ElementSelectorFlags::ANCHORS_RELATIVE_SELECTOR
                            | ElementSelectorFlags::ANCHORS_RELATIVE_SELECTOR_NON_SUBJECT,
                    ) {
                        if let Some(mut data) = parent.mutate_data() {
                            data.hint |= RestyleHint::RESTYLE_SELF;
                        }
                    }
                }
            }
            let inherited = inherited_search_direction(element);
            if inherited.is_empty() {
                return;
            }
            if let Some(next) = next {
                next.apply_selector_flags(search_direction);
            }
            if let (Some(prev), Some(next)) = (prev, next) {
                self.invalidate_relative_selectors_for_sibling_side_effects(prev, next);
            }
            self.mutation_invalidator(element, SiblingTraversalMap::default())
                .invalidate_relative_selectors_for_dom_mutation(
                    true,
                    &self.stylist,
                    inherited,
                    DomMutationOperation::Remove,
                );
        });
    }

    fn restyle_relative_anchors_on_insert(&self, parent: WaveNode<'_>) {
        let mut anchor = Some(parent);
        while let Some(node) = anchor {
            let flags = node
                .element()
                .map_or_else(ElementSelectorFlags::empty, |el| el.selector_flags());
            if flags.intersects(ElementSelectorFlags::ANCHORS_RELATIVE_SELECTOR_NON_SUBJECT) {
                if let Some(mut data) = node.mutate_data() {
                    data.hint |= RestyleHint::RESTYLE_SELF | RestyleHint::RESTYLE_DESCENDANTS;
                }
            } else if flags.intersects(ElementSelectorFlags::ANCHORS_RELATIVE_SELECTOR) {
                if let Some(mut data) = node.mutate_data() {
                    data.hint |= RestyleHint::RESTYLE_SELF;
                }
            }
            anchor = selectors::Element::parent_element(&node);
        }
    }

    /// Invalidate `:has()` anchors after a node is linked.
    pub(crate) fn invalidate_relative_selectors_for_insertion(&self, node_id: NodeId) {
        use selectors::Element as _;

        with_doc(self, |_| {
            let Some(element) = self.relative_selector_mutation_target(node_id) else {
                return;
            };
            let inherited = inherited_search_direction(element);
            let siblings = (
                element.prev_sibling_element(),
                element.next_sibling_element(),
            );
            if let (Some(prev), Some(next)) = siblings {
                if prev
                    .relative_selector_search_direction()
                    .intersects(ElementSelectorFlags::RELATIVE_SELECTOR_SEARCH_DIRECTION_SIBLING)
                {
                    element.apply_selector_flags(
                        ElementSelectorFlags::RELATIVE_SELECTOR_SEARCH_DIRECTION_SIBLING,
                    );
                    self.invalidate_relative_selectors_for_sibling_side_effects(prev, next);
                } else if let Some(parent) = selectors::Element::parent_element(&element) {
                    let can_break = self.has_relative_selectors()
                        && parent
                            .element()
                            .map_or_else(ElementSelectorFlags::empty, |el| el.selector_flags())
                            .intersects(ElementSelectorFlags::HAS_SLOW_SELECTOR_LATER_SIBLINGS);
                    if can_break {
                        self.restyle_relative_anchors_on_insert(parent);
                    }
                }
            }
            if inherited.is_empty() {
                return;
            }
            self.mutation_invalidator(element, SiblingTraversalMap::default())
                .invalidate_relative_selectors_for_dom_mutation(
                    true,
                    &self.stylist,
                    inherited,
                    DomMutationOperation::Insert,
                );
        });
    }

    /// Invalidate `:has()` anchors reading an edge or `:nth-*` position.
    pub(crate) fn invalidate_relative_selector_ts_dependency(
        &self,
        node_id: NodeId,
        state: TSStateForInvalidation,
    ) {
        with_doc(self, |_| {
            let Some(element) = self.relative_selector_mutation_target(node_id) else {
                return;
            };
            self.mutation_invalidator(element, SiblingTraversalMap::default())
                .invalidate_relative_selectors_for_this(
                    &self.stylist,
                    |element, scope, data, quirks_mode, collector| {
                        data.relative_invalidation_map_attributes()
                            .ts_state_to_selector
                            .lookup_with_additional(
                                *element,
                                quirks_mode,
                                None,
                                &[],
                                ElementState::empty(),
                                |dependency| {
                                    if dependency.state.intersects(state) {
                                        collector.add_dependency(&dependency.dep, *element, scope);
                                    }
                                    true
                                },
                            );
                    },
                );
        });
    }
}

#[cfg(test)]
mod tests;
