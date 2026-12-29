// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Arena-backed computed style pool with structural dedup and copy-on-write chains.

use std::cell::RefCell;
use std::hash::Hasher;
use std::sync::OnceLock;

use rustc_hash::FxHashMap;

use crate::atom::{AtomId, AtomTable};
use crate::hash::KeyedHasher;
use crate::limits::RETAINED_POOL_GROWTH_BYTES;
use crate::properties::ext::ExtValue;
use crate::properties::{property_meta, PropertyId};
use crate::values::calc::CalcNode;
use crate::values::color::Color;

pub mod bg_filters;
pub mod content;
pub mod grid;
pub(crate) mod legacy_gradients;
pub(crate) mod serialize;
#[cfg(test)]
mod serialize_safety;
pub mod shadows_transforms;
pub mod shapes;
mod svg_path;
pub(crate) mod types;

pub use content::{Content, ContentItem};
pub use types::*;

/// Chain steps walked before a lookup may build a checkpoint for its start id.
const CHECKPOINT_WALK_STEPS: usize = 32;

/// Deep walks a chain head needs before its checkpoint map is built.
const CHECKPOINT_HOT_WALKS: u8 = 2;

/// Total checkpoint entries kept across all heads before checkpoints stop growing.
const MAX_CHECKPOINT_ENTRIES: usize = 65_536;

/// Deep-walk counter slots; heads at or past this id are never tracked.
const MAX_DEEP_WALK_SLOTS: usize = MAX_CHECKPOINT_ENTRIES;

/// Reset floor for a restyle pass; pools above it also need four times the last fresh size.
const RETAINED_POOL_FLOOR: usize = 8 * 1024 * 1024;
const RETAINED_POOL_GROWTH: usize = 4;

trait PoolIndex: Copy {
    fn from_index(index: usize) -> Self;
    fn index(self) -> usize;
}

macro_rules! pool_index {
    ($($name:ident),* $(,)?) => {
        $(
            impl PoolIndex for $name {
                fn from_index(index: usize) -> Self {
                    Self(index as u32)
                }
                fn index(self) -> usize {
                    self.0 as usize
                }
            }
        )*
    };
}

pool_index!(
    StyleId,
    RareLayoutId,
    PaintStyleId,
    CustomPropsId,
    ExtId,
    FontFamilyId,
    GridStyleId,
    EffectsStyleId,
    ColorId,
    ContentId,
    CalcExprId
);

/// Hashes a value and reports whether it was already canonical, plus its heap payload.
#[inline(never)]
fn hash_item_checked<T: FieldOps>(value: &T) -> (u32, bool, usize) {
    let mut hasher = KeyedHasher::default();
    let canonical = value.hash_field(&mut hasher);
    (hasher.finish() as u32, canonical, hasher.payload())
}

#[inline(never)]
pub(crate) fn hash_item<T: FieldOps>(value: &T) -> u32 {
    hash_item_checked(value).0
}

pub(crate) fn only_transforms(fx: &EffectsStyle) -> bool {
    fx.box_shadows.is_empty()
        && fx.text_shadows.is_empty()
        && fx.filters.is_empty()
        && fx.background_images.is_empty()
        && fx.clip_path.is_none()
}

/// Current value of every custom property at one chain head, indexed by name.
/// Chain links never change, so the view is right whenever the asked id is `head`.
#[derive(Clone, Debug, Default)]
struct CustomPropView {
    head: CustomPropsId,
    epoch: u32,
    slots: Vec<(u32, u32)>,
}

/// Marks an inherited-chain cache entry that holds a base to derive from, not the chain.
const DEFERRED_RESET: u32 = 1 << 31;

/// Taint bit of a packed view slot; atoms stay below it like `CUSTOM_TAINT`.
const VIEW_TAINT: u32 = 1 << 31;

/// Pack a view slot value: zero is no value, else the atom index plus one.
#[inline]
fn pack_view_value(value: Option<AtomId>, taint: bool) -> u32 {
    match value {
        Some(atom) => {
            let bit = if taint { VIEW_TAINT } else { 0 };
            (atom.as_u32() + 1) | bit
        }
        None => 0,
    }
}

#[inline]
fn unpack_view_value(packed: u32) -> Option<AtomId> {
    match packed & !VIEW_TAINT {
        0 => None,
        other => Some(AtomId(other - 1)),
    }
}

impl CustomPropView {
    fn get_packed(&self, id: CustomPropsId, name: AtomId) -> Option<u32> {
        if self.epoch == 0 || self.head != id {
            return None;
        }
        match self.slots.get(name.as_u32() as usize) {
            Some(&(epoch, packed)) if epoch == self.epoch => Some(packed),
            _ => Some(0),
        }
    }

    /// `None` when the view is not at `id`; `Some(None)` when the property has no value there.
    fn get(&self, id: CustomPropsId, name: AtomId) -> Option<Option<AtomId>> {
        self.get_packed(id, name).map(unpack_view_value)
    }

    fn get_entry(&self, id: CustomPropsId, name: AtomId) -> Option<(Option<AtomId>, bool)> {
        let packed = self.get_packed(id, name)?;
        Some((unpack_view_value(packed), packed & VIEW_TAINT != 0))
    }

    fn restart(&mut self, head: CustomPropsId) {
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            self.slots.clear();
            self.epoch = 1;
        }
        self.head = head;
    }

    fn slot(&mut self, name: AtomId) -> &mut (u32, u32) {
        let at = name.as_u32() as usize;
        if self.slots.len() <= at {
            self.slots.resize(at + 1, (0, 0));
        }
        &mut self.slots[at]
    }

    /// Record an inherited link; links nearer the head were recorded first and win.
    fn fill(&mut self, name: AtomId, value: Option<AtomId>, taint: bool) {
        let epoch = self.epoch;
        let packed = pack_view_value(value, taint);
        let slot = self.slot(name);
        if slot.0 != epoch {
            *slot = (epoch, packed);
        }
    }

    fn advance(
        &mut self,
        parent: CustomPropsId,
        id: CustomPropsId,
        name: AtomId,
        value: Option<AtomId>,
        taint: bool,
    ) {
        if self.epoch == 0 || self.head != parent {
            return;
        }
        *self.slot(name) = (self.epoch, pack_view_value(value, taint));
        self.head = id;
    }
}

fn table_capacity(count: usize) -> usize {
    let mut cap = 4usize;
    while cap * 7 < count * 10 {
        cap *= 2;
    }
    cap
}

/// Open-addressed slot table shared by every interner instantiation.
#[derive(Clone, Debug)]
struct HashSlots {
    slots: Vec<(u32, u32)>,
}

impl HashSlots {
    fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    fn clear(&mut self) {
        self.slots = Vec::new();
    }

    fn place(slots: &mut [(u32, u32)], hash: u32, stored: u32) {
        let Some(mask) = slots.len().checked_sub(1) else {
            return;
        };
        let mut pos = hash as usize & mask;
        while slots.get(pos).is_some_and(|&(_, s)| s != 0) {
            pos = (pos + 1) & mask;
        }
        if let Some(slot) = slots.get_mut(pos) {
            *slot = (hash, stored);
        }
    }

    /// Rebuild the table at cap entries, asking hash_at for each item hash.
    #[cold]
    #[inline(never)]
    fn rebuild(&mut self, cap: usize, count: usize, hash_at: &mut dyn FnMut(usize) -> u32) {
        // Free the old table first so a grow holds one table, not two.
        self.slots = Vec::new();
        let mut slots = vec![(0u32, 0u32); cap];
        for index in 0..count {
            Self::place(&mut slots, hash_at(index), index as u32 + 1);
        }
        self.slots = slots;
    }

    /// Insert a new item, growing the table when it would pass 70% load.
    #[cold]
    #[inline(never)]
    fn insert_new(
        &mut self,
        hash: u32,
        idx: u32,
        count: usize,
        hash_at: &mut dyn FnMut(usize) -> u32,
    ) {
        if count * 10 > self.slots.len() * 7 {
            self.rebuild(self.slots.len() * 2, count, hash_at);
        } else {
            Self::place(&mut self.slots, hash, idx + 1);
        }
    }

    /// Stored item index plus one for hash when eq matches its item.
    #[inline]
    fn find(&self, hash: u32, mut eq: impl FnMut(usize) -> bool) -> Option<u32> {
        let mask = self.slots.len().checked_sub(1)?;
        let mut pos = hash as usize & mask;
        loop {
            let (slot_hash, stored) = *self.slots.get(pos)?;
            if stored == 0 {
                return None;
            }
            let index = stored.saturating_sub(1) as usize;
            if slot_hash == hash && eq(index) {
                return Some(stored);
            }
            pos = (pos + 1) & mask;
        }
    }
}

#[derive(Clone, Debug)]
struct Interner<T: 'static, Id> {
    items: Vec<T>,
    // Static initial value so get() never indexes out of bounds.
    initial: &'static T,
    slots: HashSlots,
    heap_bytes: usize,
    _id: std::marker::PhantomData<Id>,
}

impl<T: FieldOps + Eq, Id: PoolIndex> Interner<T, Id> {
    /// Build an interner with a static initial item and no storage until first use.
    fn with_initial_lazy(initial: &'static T) -> Self {
        Self {
            initial,
            items: Vec::new(),
            slots: HashSlots { slots: Vec::new() },
            heap_bytes: 0,
            _id: std::marker::PhantomData,
        }
    }

    #[inline(never)]
    fn intern_ref(&mut self, value: &T) -> Id {
        if self.slots.is_empty() && self.initial == value {
            return Id::from_index(0);
        }
        let (hash, canonical, payload) = hash_item_checked(value);
        if !canonical {
            return self.intern_ref(&value.canon_field());
        }
        self.ensure_slots();
        if let Some(id) = self.lookup_id(hash, value) {
            return id;
        }
        self.push_new(value.clone(), hash, payload)
    }

    fn get(&self, id: Id) -> &T {
        self.items.get(id.index()).unwrap_or(self.initial)
    }

    fn retained_bytes(&self) -> usize {
        self.items.len() * std::mem::size_of::<T>()
            + self.slots.slots.len() * std::mem::size_of::<(u32, u32)>()
            + self.heap_bytes
    }

    fn release_lookup(&mut self) {
        self.slots.clear();
        self.items.shrink_to_fit();
    }

    fn ensure_slots(&mut self) {
        if self.slots.is_empty() {
            if self.items.is_empty() {
                self.items.push((*self.initial).clone());
            }
            let items = &self.items;
            self.slots
                .rebuild(table_capacity(items.len()), items.len(), &mut |index| {
                    hash_item(&items[index])
                });
        }
    }

    fn lookup_id(&self, hash: u32, value: &T) -> Option<Id> {
        let items = &self.items;
        let stored = self
            .slots
            .find(hash, |index| items.get(index) == Some(value))?;
        Some(Id::from_index(stored.saturating_sub(1) as usize))
    }

    fn find_id(&self, value: &T) -> Option<Id> {
        if self.slots.is_empty() {
            return (self.initial == value).then_some(Id::from_index(0));
        }
        let (hash, canonical, _) = hash_item_checked(value);
        if !canonical {
            return self.find_id(&value.canon_field());
        }
        self.lookup_id(hash, value)
    }

    #[cold]
    #[inline(never)]
    fn push_new(&mut self, value: T, hash: u32, payload: usize) -> Id {
        self.heap_bytes = self.heap_bytes.saturating_add(payload);
        let id = Id::from_index(self.items.len());
        self.items.push(value);
        let items = &self.items;
        self.slots
            .insert_new(hash, id.index() as u32, items.len(), &mut |index| {
                hash_item(&items[index])
            });
        id
    }
}

#[derive(Clone, Debug)]
struct InheritedInterner<T: 'static, Id> {
    inner: Interner<T, Id>,
    inherited: Vec<Id>,
}

impl<T: FieldOps + Eq, Id: PoolIndex> InheritedInterner<T, Id> {
    fn with_initial_lazy(initial: &'static T) -> Self {
        Self {
            inner: Interner::with_initial_lazy(initial),
            inherited: Vec::new(),
        }
    }

    #[inline(never)]
    fn intern(&mut self, value: T, project: fn(T) -> T) -> Id {
        self.inner.ensure_slots();
        let (hash, canonical, payload) = hash_item_checked(&value);
        if !canonical {
            return self.intern(value.canon_field(), project);
        }
        if let Some(id) = self.inner.lookup_id(hash, &value) {
            return id;
        }
        self.intern_new(value, hash, payload, project)
    }

    #[cold]
    #[inline(never)]
    fn intern_new(&mut self, value: T, hash: u32, payload: usize, project: fn(T) -> T) -> Id {
        let projection = project(value.clone());
        let inherited = if projection == value {
            None
        } else {
            Some(self.intern(projection, project))
        };
        if self.inherited.is_empty() {
            self.inherited.push(Id::from_index(0));
        }
        self.inherited.reserve(1);
        let id = self.inner.push_new(value, hash, payload);
        self.inherited.push(inherited.unwrap_or(id));
        id
    }

    fn get(&self, id: Id) -> &T {
        self.inner.get(id)
    }

    fn retained_bytes(&self) -> usize {
        self.inner.retained_bytes() + self.inherited.len() * std::mem::size_of::<Id>()
    }

    fn inherited_id(&self, id: Id) -> Id {
        self.inherited
            .get(id.index())
            .copied()
            .unwrap_or(Id::from_index(0))
    }

    fn release_lookup(&mut self) {
        self.inner.release_lookup();
        self.inherited.shrink_to_fit();
    }
}

// Interner keeps only vector headers plus a static initial pointer.
#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Interner<ComputedBox, StyleId>>() == 64);

static INITIAL_EXT: OnceLock<ExtStyle> = OnceLock::new();
static INITIAL_GRID: OnceLock<grid::GridStyle> = OnceLock::new();
static INITIAL_EFFECTS: OnceLock<EffectsStyle> = OnceLock::new();
static INITIAL_CONTENT: Content = Content::Normal;
const INITIAL_FONT_FAMILY: &[String] = &[];
static INITIAL_FONT_FAMILY_NAMES: Vec<String> = Vec::new();
static INITIAL_CALC: CalcNode = CalcNode::Linear { px: 0.0, pct: 0.0 };
static INITIAL_COLOR: Color = Color::TRANSPARENT_BLACK;
/// Largest table index a `ColorRef` can hold; 0 and `CURRENT` are reserved values.
const MAX_COLOR_INDEX: usize = 0x00FF_FFFE;
static INITIAL_BOX: ComputedBox = ComputedBox::DEFAULT;
static INITIAL_RARE_LAYOUT: RareLayout = RareLayout::DEFAULT;
static INITIAL_PAINT: PaintStyle = PaintStyle::DEFAULT;
static INITIAL_CUSTOM_PROP: CustomPropsEntry = CustomPropsEntry {
    parent: CustomPropsId(0),
    name: AtomId::EMPTY,
    value: None,
};

fn initial_ext() -> &'static ExtStyle {
    INITIAL_EXT.get_or_init(ExtStyle::default)
}

fn ext_inherited_projection(style: ExtStyle) -> ExtStyle {
    if style.0.iter().all(|(id, _)| property_meta(*id).inherited) {
        return style;
    }
    let rows: Vec<_> = Vec::from(style.0)
        .into_iter()
        .filter(|(id, _)| property_meta(*id).inherited)
        .collect();
    ExtStyle(rows.into_boxed_slice())
}

fn initial_grid() -> &'static grid::GridStyle {
    INITIAL_GRID.get_or_init(grid::GridStyle::default)
}

fn initial_effects() -> &'static EffectsStyle {
    INITIAL_EFFECTS.get_or_init(EffectsStyle::default)
}

fn initial_content() -> &'static Content {
    &INITIAL_CONTENT
}

/// Rarely used interners, allocated on first non-initial value.
#[derive(Clone, Debug)]
struct ColdPools {
    exts: InheritedInterner<ExtStyle, ExtId>,
    font_families: Interner<Vec<String>, FontFamilyId>,
    grids: Interner<grid::GridStyle, GridStyleId>,
    effects: Interner<EffectsStyle, EffectsStyleId>,
    contents: Interner<Content, ContentId>,
    calc_exprs: Interner<CalcNode, CalcExprId>,
    colors: Interner<Color, ColorId>,
}

impl ColdPools {
    fn new() -> Self {
        Self {
            exts: InheritedInterner::with_initial_lazy(initial_ext()),
            font_families: Interner::with_initial_lazy(&INITIAL_FONT_FAMILY_NAMES),
            grids: Interner::with_initial_lazy(initial_grid()),
            effects: Interner::with_initial_lazy(initial_effects()),
            contents: Interner::with_initial_lazy(initial_content()),
            calc_exprs: Interner::with_initial_lazy(&INITIAL_CALC),
            colors: Interner::with_initial_lazy(&INITIAL_COLOR),
        }
    }

    fn retained_bytes(&self) -> usize {
        self.exts.retained_bytes()
            + self.font_families.retained_bytes()
            + self.grids.retained_bytes()
            + self.effects.retained_bytes()
            + self.contents.retained_bytes()
            + self.calc_exprs.retained_bytes()
            + self.colors.retained_bytes()
    }
}

/// Lazily built custom property chain checkpoints and deep-walk counters.
#[derive(Clone, Debug, Default)]
struct CustomPropIndex {
    /// (head, name) entries plus a (head, AtomId::EMPTY) marker for each checkpointed head
    /// holding that head's nearest checkpointed ancestor, or zero at the chain root.
    checkpoints: FxHashMap<(CustomPropsId, AtomId), CustomPropsId>,
    deep_walks: Vec<u8>,
    checkpoint_entries: usize,
    checkpoints_frozen: bool,
}

/// Atom table built on first intern so an unused pool allocates nothing.
/// `None` behaves exactly like a fresh table holding only the empty atom.
#[derive(Clone, Debug, Default)]
struct LazyAtomTable(Option<Box<AtomTable>>);

impl LazyAtomTable {
    fn get(&self, value: &str) -> Option<AtomId> {
        match &self.0 {
            Some(table) => table.get(value),
            None if value.is_empty() => Some(AtomId::EMPTY),
            None => None,
        }
    }

    fn intern(&mut self, value: &str) -> AtomId {
        self.0
            .get_or_insert_with(|| Box::new(AtomTable::new_without_ci_hashes()))
            .intern(value)
    }

    fn resolve(&self, id: AtomId) -> &str {
        self.0.as_ref().map_or("", |table| table.resolve(id))
    }

    fn byte_len(&self) -> usize {
        self.0.as_ref().map_or(0, |table| table.byte_len())
    }

    fn retained_bytes(&self) -> usize {
        self.0.as_ref().map_or(0, |table| {
            table.byte_len() + table.len() * std::mem::size_of::<u32>()
        })
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.0.as_ref().map_or(1, |table| table.len())
    }

    fn release_lookup(&mut self) {
        if let Some(table) = &mut self.0 {
            table.release_lookup();
        }
    }
}

/// Computed `line-height` of the initial style, used by `rlh` on the root element.
pub(crate) const INITIAL_ROOT_LINE_HEIGHT: f32 = 19.2;

/// Per-document style pool; every interned index 0 is the CSS initial value.
#[derive(Clone, Debug)]
pub struct StylePool {
    boxes: Interner<ComputedBox, StyleId>,
    rares: InheritedInterner<RareLayout, RareLayoutId>,
    paints: InheritedInterner<PaintStyle, PaintStyleId>,
    custom_props: Interner<CustomPropsEntry, CustomPropsId>,
    custom_prop_values: LazyAtomTable,
    has_taint: bool,
    custom_prop_index: RefCell<CustomPropIndex>,
    custom_prop_view: CustomPropView,
    current_color_pending: bool,
    retained_limit: usize,
    retained_base: usize,
    pub(crate) root_line_height: f32,
    inherited_custom_cache: Vec<u32>,
    registry_revision: u64,
    ext_initials: RefCell<FxHashMap<PropertyId, ExtValue>>,
    cold: Option<Box<ColdPools>>,
    atoms: LazyAtomTable,
    transform_scratch: Vec<shadows_transforms::TransformOp>,
}

impl Default for StylePool {
    fn default() -> Self {
        Self::new()
    }
}

/// Define `StylePool` getters that read a cold interner, falling back to its initial value.
macro_rules! cold_getter {
    ($($vis:vis fn $name:ident($idty:ty) -> $out:ty = $field:ident, $fallback:expr;)*) => {
        $(
            $vis fn $name(&self, id: $idty) -> &$out {
                match &self.cold {
                    Some(cold) => cold.$field.get(id),
                    None => $fallback,
                }
            }
        )*
    };
}

impl StylePool {
    pub fn new() -> Self {
        Self {
            boxes: Interner::with_initial_lazy(&INITIAL_BOX),
            rares: InheritedInterner::with_initial_lazy(&INITIAL_RARE_LAYOUT),
            paints: InheritedInterner::with_initial_lazy(&INITIAL_PAINT),
            custom_props: Interner::with_initial_lazy(&INITIAL_CUSTOM_PROP),
            custom_prop_values: LazyAtomTable::default(),
            has_taint: false,
            custom_prop_index: RefCell::new(CustomPropIndex::default()),
            custom_prop_view: CustomPropView::default(),
            current_color_pending: false,
            retained_limit: RETAINED_POOL_FLOOR,
            retained_base: 0,
            root_line_height: INITIAL_ROOT_LINE_HEIGHT,
            inherited_custom_cache: Vec::new(),
            registry_revision: 0,
            ext_initials: RefCell::new(FxHashMap::default()),
            cold: None,
            atoms: LazyAtomTable::default(),
            transform_scratch: Vec::new(),
        }
    }

    pub fn get(&self, id: StyleId) -> &ComputedBox {
        self.boxes.get(id)
    }

    pub fn rare_layout(&self, id: RareLayoutId) -> &RareLayout {
        self.rares.get(id)
    }

    /// Effective zoom of a computed style; 1.0 when no zoom applies.
    pub fn effective_zoom(&self, id: StyleId) -> f32 {
        self.rare_layout(self.get(id).rare_layout).effective_zoom
    }

    pub fn paint(&self, id: PaintStyleId) -> &PaintStyle {
        self.paints.get(id)
    }

    cold_getter! {
        pub fn ext_style(ExtId) -> ExtStyle = exts, initial_ext();
    }

    pub fn ext_value(&self, id: ExtId, prop: PropertyId) -> Option<&ExtValue> {
        let style = self.ext_style(id);
        style
            .0
            .binary_search_by_key(&prop, |(id, _)| *id)
            .ok()
            .map(|index| &style.0[index].1)
    }

    pub(crate) fn ext_initial_cached(&self, id: PropertyId) -> Option<ExtValue> {
        self.ext_initials.borrow().get(&id).cloned()
    }

    pub(crate) fn cache_ext_initial(&self, id: PropertyId, value: ExtValue) {
        self.ext_initials.borrow_mut().insert(id, value);
    }

    cold_getter! {
        pub fn font_families(FontFamilyId) -> [String] = font_families, INITIAL_FONT_FAMILY;
        pub fn grid(GridStyleId) -> grid::GridStyle = grids, initial_grid();
        pub fn effects(EffectsStyleId) -> EffectsStyle = effects, initial_effects();
        pub fn content(ContentId) -> Content = contents, initial_content();
    }

    pub fn intern_box(&mut self, style: ComputedBox) -> StyleId {
        self.intern_box_ref(&style)
    }

    pub fn intern_box_ref(&mut self, style: &ComputedBox) -> StyleId {
        self.boxes.intern_ref(style)
    }

    pub fn intern_rare_layout(&mut self, rare: RareLayout) -> RareLayoutId {
        self.rares.intern(rare, RareLayout::inherited_projection)
    }

    pub fn intern_paint(&mut self, paint: PaintStyle) -> PaintStyleId {
        self.paints.intern(paint, PaintStyle::inherited_projection)
    }

    pub fn intern_ext(&mut self, style: ExtStyle) -> ExtId {
        if style.0.is_empty() {
            return ExtId(0);
        }
        self.cold_pools()
            .exts
            .intern(style, ext_inherited_projection)
    }

    pub fn intern_font_families(&mut self, names: Vec<String>) -> FontFamilyId {
        if self.cold.is_none() && names.is_empty() {
            return FontFamilyId(0);
        }
        self.cold_pools().font_families.intern_ref(&names)
    }

    pub fn intern_grid(&mut self, value: grid::GridStyle) -> GridStyleId {
        if self.cold.is_none() && value == *initial_grid() {
            return GridStyleId(0);
        }
        self.cold_pools().grids.intern_ref(&value)
    }

    pub fn intern_effects(&mut self, value: EffectsStyle) -> EffectsStyleId {
        if self.cold.is_none() && value == *initial_effects() {
            return EffectsStyleId(0);
        }
        self.cold_pools().effects.intern_ref(&value)
    }

    pub fn intern_content(&mut self, value: Content) -> ContentId {
        if self.cold.is_none() && value == INITIAL_CONTENT {
            return ContentId(0);
        }
        self.cold_pools().contents.intern_ref(&value)
    }

    pub fn intern_effects_transforms(
        &mut self,
        ops: &[shadows_transforms::TransformOp],
    ) -> EffectsStyleId {
        if ops.is_empty() {
            return EffectsStyleId(0);
        }
        let mut effects = EffectsStyle {
            transforms: std::mem::take(&mut self.transform_scratch),
            ..EffectsStyle::default()
        };
        effects.transforms.clear();
        effects.transforms.extend_from_slice(ops);
        let id = self.cold_pools().effects.intern_ref(&effects);
        self.transform_scratch = std::mem::take(&mut effects.transforms);
        id
    }

    pub(crate) fn intern_calc_expr(&mut self, expr: CalcNode) -> CalcExprId {
        self.cold_pools().calc_exprs.intern_ref(&expr)
    }

    pub fn resolve_calc_expr(&self, id: CalcExprId, basis_px: f32) -> f32 {
        let value = match &self.cold {
            Some(cold) => match cold.calc_exprs.get(id) {
                CalcNode::Size | CalcNode::CalcSize { .. } => f32::NAN,
                node => node.resolve(basis_px, 0.0),
            },
            None => 0.0,
        };
        crate::computed::types::clamp_length_px(value)
    }

    cold_getter! {
        pub fn calc_expr(CalcExprId) -> CalcNode = calc_exprs, &INITIAL_CALC;
    }

    /// Intern a color: pack its 8-bit value when that serializes the same, else store it.
    pub fn intern_color(&mut self, color: Color) -> ColorRef {
        if let Some(bytes) = color.exact_rgba8() {
            let rgba = Rgba8(bytes);
            if ColorRef::can_inline(rgba) {
                return ColorRef::from_rgba8(rgba);
            }
        }
        self.intern_full_color(color)
    }

    #[cold]
    #[inline(never)]
    fn intern_full_color(&mut self, color: Color) -> ColorRef {
        self.intern_full_color_with_limit(color, MAX_COLOR_INDEX)
    }

    #[cold]
    #[inline(never)]
    fn intern_full_color_with_limit(&mut self, color: Color, max_index: usize) -> ColorRef {
        let cold = self.cold_pools();
        if let Some(id) = cold.colors.find_id(&color) {
            return ColorRef::from_index(id.0);
        }
        if cold.colors.items.len() > max_index {
            let rgba = Rgba8(color.to_rgba8());
            if ColorRef::can_inline(rgba) {
                return ColorRef::from_rgba8(rgba);
            }
            return ColorRef::TRANSPARENT;
        }
        ColorRef::from_index(cold.colors.intern_ref(&color).0)
    }

    /// Record that a nested `currentcolor` resolved before the element's `color` settled.
    pub(crate) fn note_current_color_pending(&mut self) {
        self.current_color_pending = true;
    }

    /// Take and clear whether a nested `currentcolor` was resolved since the last call.
    pub(crate) fn take_current_color_pending(&mut self) -> bool {
        std::mem::take(&mut self.current_color_pending)
    }

    /// Full color for a reference; inline values convert without a table lookup.
    pub fn color(&self, color: ColorRef) -> Color {
        match self.full_color(color) {
            Some(full) => *full,
            None => Color::from_rgba8(color.rgba8().0),
        }
    }

    /// 8-bit sRGB value for a reference; inline values need no table lookup.
    pub fn color_rgba8(&self, color: ColorRef) -> Rgba8 {
        match self.full_color(color) {
            Some(full) => Rgba8(full.to_rgba8()),
            None => color.rgba8(),
        }
    }

    /// Write the computed text of a color reference.
    pub fn write_color(&self, color: ColorRef, out: &mut String) {
        match self.full_color(color) {
            Some(full) => full.write(out),
            None => serialize::push_color(color.rgba8(), out),
        }
    }

    #[inline]
    fn full_color(&self, color: ColorRef) -> Option<&Color> {
        if !color.is_full() {
            return None;
        }
        Some(match &self.cold {
            Some(cold) => cold.colors.get(ColorId(color.full_index())),
            None => &INITIAL_COLOR,
        })
    }

    /// Full colors held in the pool's table.
    #[cfg(test)]
    pub(crate) fn color_table_len(&self) -> usize {
        self.cold
            .as_ref()
            .map_or(0, |cold| cold.colors.items.len().saturating_sub(1))
    }

    #[cold]
    #[inline(never)]
    fn cold_pools(&mut self) -> &mut ColdPools {
        self.cold.get_or_insert_with(|| Box::new(ColdPools::new()))
    }

    /// Intern a custom property name so serialization can resolve it by string.
    pub fn lookup_atom(&self, name: &str) -> Option<AtomId> {
        self.atoms.get(name)
    }

    pub fn atom_text(&self, id: AtomId) -> &str {
        self.atoms.resolve(id)
    }

    pub fn intern_atom(&mut self, name: &str) -> AtomId {
        self.atoms.intern(name)
    }

    /// Drop lookup indexes and spare capacity for read-only use after styling.
    #[cold]
    #[inline(never)]
    pub fn release_lookup_tables(&mut self) {
        self.boxes.release_lookup();
        self.rares.release_lookup();
        self.paints.release_lookup();
        self.custom_props.release_lookup();
        let index = self.custom_prop_index.get_mut();
        index.checkpoints_frozen = true;
        index.checkpoints.clear();
        index.checkpoints.shrink_to_fit();
        index.deep_walks.clear();
        index.deep_walks.shrink_to_fit();
        index.checkpoint_entries = 0;
        self.custom_prop_view = CustomPropView::default();
        self.inherited_custom_cache.clear();
        self.inherited_custom_cache.shrink_to_fit();
        if let Some(cold) = &mut self.cold {
            cold.exts.release_lookup();
            cold.font_families.release_lookup();
            cold.grids.release_lookup();
            cold.effects.release_lookup();
            cold.contents.release_lookup();
            cold.calc_exprs.release_lookup();
            cold.colors.release_lookup();
        }
        self.atoms.release_lookup();
        self.custom_prop_values.release_lookup();
        self.ext_initials.borrow_mut().shrink_to_fit();
        self.transform_scratch.shrink_to_fit();
    }

    pub(crate) fn set_custom_prop(
        &mut self,
        parent: CustomPropsId,
        name: AtomId,
        value: impl AsRef<str>,
    ) -> CustomPropsId {
        self.set_custom_prop_tainted(parent, name, value, false)
    }

    /// Set a custom property value and its attr() taint bit.
    pub(crate) fn set_custom_prop_tainted(
        &mut self,
        parent: CustomPropsId,
        name: AtomId,
        value: impl AsRef<str>,
        taint: bool,
    ) -> CustomPropsId {
        let value = value.as_ref();
        let viewed = self.custom_prop_view.get(parent, name);
        if viewed.is_some_and(|current| self.custom_prop_value(current) == Some(value))
            && self.custom_prop_tainted(parent, name) == taint
        {
            return parent;
        }
        let value_id = self.custom_prop_values.intern(value);
        if viewed.is_none()
            && self.custom_prop_atom(parent, name) == Some(value_id)
            && self.custom_prop_tainted(parent, name) == taint
        {
            return parent;
        }
        self.push_custom_prop(parent, name, Some(value_id), taint)
    }

    /// Total UTF-8 bytes of distinct custom property values interned for the document.
    pub fn custom_prop_text_bytes(&self) -> usize {
        self.custom_prop_values.byte_len()
    }

    /// O(1) estimate of bytes retained by every interner and text table in the pool.
    pub fn retained_bytes(&self) -> usize {
        let mut bytes = self.boxes.retained_bytes()
            + self.rares.retained_bytes()
            + self.paints.retained_bytes()
            + self.custom_props.retained_bytes()
            + self.custom_prop_values.retained_bytes()
            + self.atoms.retained_bytes()
            + self.inherited_custom_cache.len() * std::mem::size_of::<u32>()
            + self.custom_prop_view.slots.len() * std::mem::size_of::<(u32, u32)>();
        if let Some(cold) = &self.cold {
            bytes = bytes.saturating_add(cold.retained_bytes());
        }
        bytes
    }

    /// True when a restyle pass should replace this pool with a fresh one.
    pub(crate) fn over_retained_limit(&self) -> bool {
        let retained = self.retained_bytes();
        retained > self.retained_limit && retained > self.retained_growth_threshold()
    }

    /// Retained bytes allowed past the fresh base: four times it, capped at 16 MiB more.
    fn retained_growth_threshold(&self) -> usize {
        let scaled = self.retained_base.saturating_mul(RETAINED_POOL_GROWTH);
        let capped = self
            .retained_base
            .saturating_add(RETAINED_POOL_GROWTH_BYTES);
        scaled.min(capped)
    }

    /// Remember a fresh pool's size so resets require real growth past it.
    pub(crate) fn remember_retained_base(&mut self) {
        self.retained_base = self.retained_bytes();
    }

    /// Copy the retained-byte floor onto a replacement pool.
    pub(crate) fn copy_pass_limits_from(&mut self, other: &StylePool) {
        self.retained_limit = other.retained_limit;
    }

    /// Set a small retained-byte floor for tests.
    #[cfg(test)]
    pub(crate) fn set_retained_limit(&mut self, limit: usize) {
        self.retained_limit = limit;
    }

    /// Drop cached registry resets when the property registry changed.
    pub(crate) fn sync_registry_revision(&mut self, revision: u64) {
        if self.registry_revision == revision {
            return;
        }
        self.registry_revision = revision;
        self.inherited_custom_cache.clear();
    }

    /// Set a substituted custom property value.
    pub(crate) fn try_set_expanded_custom_prop(
        &mut self,
        parent: CustomPropsId,
        name: AtomId,
        value: impl AsRef<str>,
        taint: bool,
    ) -> CustomPropsId {
        let value = value.as_ref();
        let viewed = self.custom_prop_view.get(parent, name);
        if viewed.is_some_and(|current| self.custom_prop_value(current) == Some(value))
            && self.custom_prop_tainted(parent, name) == taint
        {
            return parent;
        }
        self.set_custom_prop_tainted(parent, name, value, taint)
    }

    /// Set a custom property whose value is already interned as `value_id`.
    pub(crate) fn set_custom_prop_id(
        &mut self,
        parent: CustomPropsId,
        name: AtomId,
        value_id: AtomId,
    ) -> CustomPropsId {
        let viewed = self.custom_prop_view.get(parent, name);
        if viewed.is_some_and(|current| current == Some(value_id))
            && !self.custom_prop_tainted(parent, name)
        {
            return parent;
        }
        if viewed.is_none()
            && self.custom_prop_atom(parent, name) == Some(value_id)
            && !self.custom_prop_tainted(parent, name)
        {
            return parent;
        }
        self.push_custom_prop(parent, name, Some(value_id), false)
    }

    /// Intern a new custom property link, cache it, and advance the view.
    pub(crate) fn push_custom_prop(
        &mut self,
        parent: CustomPropsId,
        name: AtomId,
        value: Option<AtomId>,
        taint: bool,
    ) -> CustomPropsId {
        // A parent from another pool must stay an older link of this pool, or the chain
        // walk never ends.
        let parent = if parent.index() >= self.custom_props.items.len() {
            CustomPropsId(0)
        } else {
            parent
        };
        let bit = if taint { types::CUSTOM_TAINT } else { 0 };
        let encoded = value.map(|atom| AtomId(atom.0 | bit));
        if taint {
            self.has_taint = true;
        }
        let id = self.custom_props.intern_ref(&CustomPropsEntry {
            parent,
            name,
            value: encoded,
        });
        self.custom_prop_view
            .advance(parent, id, name, value, taint);
        id
    }

    /// Shadow an inherited custom property with a tombstone that stops the walk.
    pub fn unset_custom_prop(&mut self, parent: CustomPropsId, name: AtomId) -> CustomPropsId {
        if self.custom_prop_atom(parent, name).is_none() {
            return parent;
        }
        self.push_custom_prop(parent, name, None, false)
    }

    /// Prepare for setting many properties on `id`, so that each one does not walk the chain.
    pub(crate) fn open_custom_prop_view(&mut self, id: CustomPropsId) {
        let view = &mut self.custom_prop_view;
        if view.epoch != 0 && view.head == id {
            return;
        }
        view.restart(id);
        let mut current = id;
        while current.0 != 0 {
            let entry = self.custom_props.get(current);
            view.fill(entry.name, entry.atom(), entry.tainted());
            current = entry.parent;
        }
    }

    fn custom_prop_value(&self, value: Option<AtomId>) -> Option<&str> {
        let atom = value?;
        Some(self.custom_prop_values.resolve(atom))
    }

    /// Parent, name, value atom and taint of one chain link.
    pub(crate) fn custom_prop_entry(
        &self,
        id: CustomPropsId,
    ) -> Option<(CustomPropsId, AtomId, Option<AtomId>, bool)> {
        if id.0 == 0 {
            return None;
        }
        let entry = self.custom_props.get(id);
        Some((entry.parent, entry.name, entry.atom(), entry.tainted()))
    }

    pub fn cached_inherited_custom_props(&self, parent: CustomPropsId) -> Option<CustomPropsId> {
        match self.inherited_custom_cache.get(parent.index()) {
            Some(&value) if value & DEFERRED_RESET == 0 => Some(CustomPropsId(value)),
            _ => None,
        }
    }

    /// Record that the chain children of `id` inherit still has to be derived from `base`.
    pub(crate) fn defer_custom_reset(&mut self, id: CustomPropsId, base: CustomPropsId) {
        let cached = self.inherited_custom_cache.get(id.index());
        let unset = cached.is_none_or(|&value| value == u32::MAX);
        if unset && base.0 < DEFERRED_RESET - 1 {
            self.cache_inherited_custom_props(id, CustomPropsId(base.0 | DEFERRED_RESET));
        }
    }

    /// Base recorded by `defer_custom_reset` for a chain that is not derived yet.
    pub(crate) fn deferred_custom_reset(&self, id: CustomPropsId) -> Option<CustomPropsId> {
        let value = *self.inherited_custom_cache.get(id.index())?;
        let deferred = value != u32::MAX && value & DEFERRED_RESET != 0;
        deferred.then_some(CustomPropsId(value & !DEFERRED_RESET))
    }

    pub fn cache_inherited_custom_props(
        &mut self,
        parent: CustomPropsId,
        inherited: CustomPropsId,
    ) {
        let at = parent.index();
        if self.inherited_custom_cache.len() <= at {
            self.inherited_custom_cache.resize(at + 1, u32::MAX);
        }
        self.inherited_custom_cache[at] = inherited.0;
    }

    pub fn get_custom_prop(&self, id: CustomPropsId, name: AtomId) -> Option<&str> {
        let atom = self.custom_prop_atom(id, name)?;
        Some(self.custom_prop_values.resolve(atom))
    }

    /// Value atom of a custom property at `id`, for callers that compare ids.
    pub(crate) fn custom_prop_atom(&self, id: CustomPropsId, name: AtomId) -> Option<AtomId> {
        self.lookup_custom_prop(id, name).0
    }

    /// True when the custom property at `id` carries an attr() taint bit.
    pub(crate) fn custom_prop_tainted(&self, id: CustomPropsId, name: AtomId) -> bool {
        self.has_taint && self.lookup_custom_prop(id, name).1
    }

    /// Value and taint from the view, checkpoint, or chain walk.
    fn lookup_custom_prop(&self, id: CustomPropsId, name: AtomId) -> (Option<AtomId>, bool) {
        if id.0 == 0 {
            return (None, false);
        }
        if let Some(entry) = self.custom_prop_view.get_entry(id, name) {
            return entry;
        }
        let items = self.custom_props.items.as_slice();
        let mut current = id;
        let mut steps = 0usize;
        let mut hit_deep = false;
        let frozen;
        {
            let index = self.custom_prop_index.borrow();
            frozen = index.checkpoints_frozen;
            let use_cp = !index.checkpoints.is_empty() && name != AtomId::EMPTY;
            let mut at_head = true;
            while current.0 != 0 {
                #[cfg(test)]
                crate::test_support::bump_work(1);
                if use_cp {
                    if let Some(&entry_id) = index.checkpoints.get(&(current, name)) {
                        let Some(entry) = items.get(entry_id.index()) else {
                            return (None, false);
                        };
                        return (entry.atom(), entry.tainted());
                    }
                    if at_head
                        && index
                            .checkpoints
                            .get(&(current, AtomId::EMPTY))
                            .is_some_and(|base| base.0 == 0)
                    {
                        return (None, false);
                    }
                }
                at_head = false;
                let Some(entry) = items.get(current.index()) else {
                    return (None, false);
                };
                if entry.name == name {
                    return (entry.atom(), entry.tainted());
                }
                current = entry.parent;
                steps += 1;
                if steps == CHECKPOINT_WALK_STEPS && !frozen {
                    hit_deep = true;
                    break;
                }
            }
        }
        if hit_deep
            && name != AtomId::EMPTY
            && self.note_deep_walk(id)
            && self.build_prop_checkpoint(id)
        {
            let Some(entry_id) = self.checkpoint_entry(id, name) else {
                return (None, false);
            };
            let Some(entry) = items.get(entry_id.index()) else {
                return (None, false);
            };
            return (entry.atom(), entry.tainted());
        }
        while current.0 != 0 {
            #[cfg(test)]
            crate::test_support::bump_work(1);
            let Some(entry) = items.get(current.index()) else {
                return (None, false);
            };
            if entry.name == name {
                return (entry.atom(), entry.tainted());
            }
            current = entry.parent;
        }
        (None, false)
    }

    /// True when any stored custom property value is attr-tainted.
    pub(crate) fn has_custom_taint(&self) -> bool {
        self.has_taint
    }

    fn checkpoint_entry(&self, id: CustomPropsId, name: AtomId) -> Option<CustomPropsId> {
        let index = self.custom_prop_index.borrow();
        let mut head = id;
        loop {
            if let Some(&entry_id) = index.checkpoints.get(&(head, name)) {
                return Some(entry_id);
            }
            let base = *index.checkpoints.get(&(head, AtomId::EMPTY))?;
            if base.0 == 0 || base == head {
                return None;
            }
            head = base;
        }
    }

    #[cold]
    #[inline(never)]
    fn note_deep_walk(&self, id: CustomPropsId) -> bool {
        let position = id.index();
        let mut state = self.custom_prop_index.borrow_mut();
        if state.checkpoints_frozen || position >= MAX_DEEP_WALK_SLOTS {
            return false;
        }
        if state.deep_walks.len() <= position {
            state.deep_walks.resize(position + 1, 0);
        }
        let Some(count) = state.deep_walks.get_mut(position) else {
            return false;
        };
        *count = count.saturating_add(1);
        *count >= CHECKPOINT_HOT_WALKS
    }

    #[cold]
    #[inline(never)]
    fn build_prop_checkpoint(&self, id: CustomPropsId) -> bool {
        let mut state = self.custom_prop_index.borrow_mut();
        if state.checkpoints_frozen || state.checkpoint_entries >= MAX_CHECKPOINT_ENTRIES {
            return false;
        }
        if state.checkpoints.contains_key(&(id, AtomId::EMPTY)) {
            return true;
        }
        let mut trail = Vec::new();
        let mut current = id;
        let mut base = CustomPropsId(0);
        while current.0 != 0 {
            if state.checkpoints.contains_key(&(current, AtomId::EMPTY)) {
                base = current;
                break;
            }
            let entry = self.custom_props.get(current);
            trail.push(current);
            current = entry.parent;
        }
        let next = state.checkpoint_entries.saturating_add(trail.len() + 1);
        if next > MAX_CHECKPOINT_ENTRIES {
            return false;
        }
        for &link in trail.iter().rev() {
            let entry = self.custom_props.get(link);
            state.checkpoints.insert((id, entry.name), link);
        }
        state.checkpoints.insert((id, AtomId::EMPTY), base);
        state.checkpoint_entries = next;
        true
    }

    pub fn inherit_from(&self, parent: StyleId) -> ComputedBox {
        let mut out = *self.get(parent);
        out.display = DisplayMode::Inline;
        out.position = PositionKind::Static;
        out.float = FloatSide::None;
        out.clear = ClearSide::None;
        out.box_sizing = BoxSizing::ContentBox;
        out.width = LengthPctAuto::Auto;
        out.height = LengthPctAuto::Auto;
        out.margin = [LengthPctAuto::Px(0.0); 4];
        out.padding = [LengthPct::Px(0.0); 4];
        out.border_width = [0.0; 4];
        out.overflow_x = OverflowMode::Visible;
        out.overflow_y = OverflowMode::Visible;
        let kept = out.flags & types::INHERITED_FLAGS;
        out.flags = kept | (types::INITIAL_FLAGS & !types::INHERITED_FLAGS);
        out.rare_layout = self.rares.inherited_id(out.rare_layout);
        out.paint = self.paints.inherited_id(out.paint);
        out.ext = match &self.cold {
            Some(cold) if out.ext.0 != 0 => cold.exts.inherited_id(out.ext),
            _ => ExtId(0),
        };
        out
    }
}

#[cfg(test)]
mod tests {
    use super::types::INITIAL_FLAGS;
    use super::*;

    #[test]
    fn initial_values_match_css_defaults() {
        let pool = StylePool::new();
        let initial = pool.get(StyleId::INITIAL);
        assert_eq!(initial.display, DisplayMode::Inline);
        assert_eq!(initial.position, PositionKind::Static);
        assert_eq!(initial.width, LengthPctAuto::Auto);
        assert_eq!(initial.margin, [LengthPctAuto::Px(0.0); 4]);
        assert_eq!(initial.font_size, 16.0);
        assert_eq!(initial.font_weight, 400.0);
        assert_eq!(initial.line_height, LineHeightValue::Normal);
        assert_eq!(initial.line_height_px(1.0), None);
        assert_eq!(initial.flags, INITIAL_FLAGS);
        let rare = pool.rare_layout(RareLayoutId(0));
        assert_eq!(rare.tab_size, crate::computed::TabSize::Number(8.0));
        assert_eq!(rare.flex_shrink, 1.0);
        assert_eq!(rare.orphans, 2);
        assert_eq!(rare.list_style_type, ListStyleType::Disc);
        let paint = pool.paint(PaintStyleId(0));
        assert_eq!(paint.color, ColorRef::BLACK);
        assert_eq!(paint.background_color, ColorRef::TRANSPARENT);
        assert_eq!(paint.opacity, 1.0);
        assert_eq!(paint.visibility, Visibility::Visible);
        assert_eq!(pool.ext_style(ExtId(0)), &ExtStyle::default());
        assert!(pool.font_families(FontFamilyId(0)).is_empty());
    }

    #[test]
    fn inherit_from_initial_matches_default() {
        let pool = StylePool::new();
        assert_eq!(pool.inherit_from(StyleId::INITIAL), ComputedBox::default());
    }

    #[test]
    fn line_height_value_resolves_against_font_size() {
        assert_eq!(LineHeightValue::Number(1.5).resolve_px(20.0), Some(30.0));
        assert_eq!(LineHeightValue::Px(24.0).resolve_px(20.0), Some(24.0));
        assert_eq!(LineHeightValue::Normal.resolve_px(20.0), None);
        assert_eq!(LineHeightValue::Px(-0.0), LineHeightValue::Px(0.0));
    }

    #[test]
    fn computed_box_stays_compact() {
        assert!(std::mem::size_of::<ComputedBox>() <= 200);
    }

    #[test]
    fn large_values_intern_and_long_chains_walk_to_the_root() {
        let mut fonts: Interner<Vec<String>, FontFamilyId> =
            Interner::with_initial_lazy(&INITIAL_FONT_FAMILY_NAMES);
        let big = vec!["x".repeat(5_000)];
        let id = fonts.intern_ref(&big);
        assert_ne!(id, FontFamilyId(0));
        assert_eq!(fonts.intern_ref(&big), id);
        let mut pool = StylePool::new();
        let accent = pool.intern_atom("--a");
        let mut head = CustomPropsId(0);
        for i in 0..4_100 {
            let value = if i % 2 == 0 { "red" } else { "blue" };
            head = pool.set_custom_prop(head, accent, value);
        }
        assert_eq!(pool.get_custom_prop(head, accent), Some("blue"));
    }

    #[test]
    fn retained_growth_threshold_is_capped_above_the_base() {
        let mut pool = StylePool::new();
        pool.retained_base = 32 * 1024 * 1024;
        assert_eq!(pool.retained_growth_threshold(), 48 * 1024 * 1024);
        pool.retained_base = 1024;
        assert_eq!(pool.retained_growth_threshold(), 4096);
        pool.retained_base = usize::MAX;
        assert_eq!(pool.retained_growth_threshold(), usize::MAX);
    }

    #[test]
    fn calc_exprs_dedup_and_resolve() {
        let mut pool = StylePool::new();
        let min = CalcNode::Min(vec![
            CalcNode::Linear { px: 10.0, pct: 0.0 },
            CalcNode::Linear { px: 0.0, pct: 50.0 },
        ]);
        let id = pool.intern_calc_expr(min.clone());
        assert_eq!(pool.intern_calc_expr(min), id);
        let max = CalcNode::Max(vec![
            CalcNode::Linear { px: 10.0, pct: 0.0 },
            CalcNode::Linear { px: 0.0, pct: 50.0 },
        ]);
        assert_ne!(pool.intern_calc_expr(max), id);
        assert_eq!(pool.resolve_calc_expr(id, 0.0), 0.0);
        assert_eq!(pool.resolve_calc_expr(id, 10.0), 5.0);
        assert_eq!(pool.resolve_calc_expr(id, 100.0), 10.0);
    }

    #[test]
    fn pool_dedups_structurally() {
        let mut pool = StylePool::new();
        let mut boxed = pool.inherit_from(StyleId::INITIAL);
        boxed.display = DisplayMode::Block;
        boxed.width = LengthPctAuto::Px(10.0);
        let id = pool.intern_box(boxed);
        assert_eq!(id, pool.intern_box(boxed));
        assert_ne!(id, StyleId::INITIAL);
        boxed.width = LengthPctAuto::Px(0.0);
        let zero = pool.intern_box(boxed);
        boxed.width = LengthPctAuto::Px(-0.0);
        assert_eq!(pool.intern_box(boxed), zero);
        boxed.width = LengthPctAuto::Px(f32::NAN);
        assert_eq!(pool.intern_box(boxed), zero);
        let rare = RareLayout {
            inset: [LengthPctAuto::Px(4.0); 4],
            ..RareLayout::default()
        };
        let rare_id = pool.intern_rare_layout(rare);
        assert_eq!(rare_id, pool.intern_rare_layout(rare));
        assert_ne!(rare_id, RareLayoutId(0));
        let paint = PaintStyle {
            color: ColorRef::from_rgba8(Rgba8::rgba(1, 2, 3, 255)),
            ..PaintStyle::default()
        };
        assert_eq!(pool.intern_paint(paint), pool.intern_paint(paint));
        let fonts = vec!["Arial".to_owned()];
        assert_eq!(
            pool.intern_font_families(fonts.clone()),
            pool.intern_font_families(fonts)
        );
        let ext = ExtStyle(Box::new([(
            PropertyId::Isolation,
            ExtValue::Keyword("isolate"),
        )]));
        assert_eq!(pool.intern_ext(ext.clone()), pool.intern_ext(ext));
        let grid = grid::GridStyle::default();
        assert_eq!(pool.intern_grid(grid.clone()), pool.intern_grid(grid));
        let effects_id = pool.intern_effects(effects_with_blur(-0.0));
        assert_eq!(effects_id, pool.intern_effects(effects_with_blur(0.0)));
    }

    fn effects_with_blur(blur: f32) -> EffectsStyle {
        EffectsStyle {
            filters: vec![bg_filters::FilterOp::Blur(blur)],
            ..EffectsStyle::default()
        }
    }

    #[test]
    fn inheritance_copies_inherited_and_resets_others() {
        let mut pool = StylePool::new();
        let accent = pool.intern_atom("--accent");
        let mut parent = pool.inherit_from(StyleId::INITIAL);
        parent.display = DisplayMode::Block;
        parent.width = LengthPctAuto::Px(200.0);
        parent.margin[0] = LengthPctAuto::Px(8.0);
        parent.border_width[1] = 2.0;
        parent.font_size = 20.0;
        parent.font_weight = 700.0;
        parent.custom_props = pool.set_custom_prop(CustomPropsId(0), accent, "red");
        parent.padding = [LengthPct::Px(5.0); 4];
        parent.rare_layout = pool.intern_rare_layout(RareLayout {
            letter_spacing: crate::computed::LengthPct::Px(1.5),
            tab_size: crate::computed::TabSize::Number(4.0),
            ..RareLayout::default()
        });
        parent.paint = pool.intern_paint(PaintStyle {
            background_color: ColorRef::WHITE,
            color: ColorRef::from_rgba8(Rgba8::rgba(10, 20, 30, 255)),
            opacity: 0.5,
            ..PaintStyle::default()
        });
        let parent_id = pool.intern_box(parent);
        let child = pool.inherit_from(parent_id);
        assert_eq!(child.display, DisplayMode::Inline);
        assert_eq!(child.width, LengthPctAuto::Auto);
        assert_eq!(child.margin[0], LengthPctAuto::Px(0.0));
        assert_eq!(child.padding, [LengthPct::Px(0.0); 4]);
        assert_eq!(child.border_width[1], 0.0);
        assert_eq!(child.font_size, 20.0);
        assert_eq!(child.font_weight, 700.0);
        assert_eq!(child.custom_props, pool.get(parent_id).custom_props);
        let rare = pool.rare_layout(child.rare_layout);
        assert_eq!(rare.letter_spacing, crate::computed::LengthPct::Px(1.5));
        assert_eq!(rare.tab_size, crate::computed::TabSize::Number(4.0));
        let paint = pool.paint(child.paint);
        assert_eq!(paint.background_color, ColorRef::TRANSPARENT);
        assert_eq!(
            paint.color,
            ColorRef::from_rgba8(Rgba8::rgba(10, 20, 30, 255))
        );
        assert_eq!(paint.opacity, 1.0);
    }

    #[test]
    fn custom_props_cow_chain_shadows_and_dedups() {
        let mut pool = StylePool::new();
        let accent = pool.intern_atom("--accent");
        let bg = pool.intern_atom("--bg");
        let p1 = pool.set_custom_prop(CustomPropsId(0), accent, "red");
        assert_eq!(pool.get_custom_prop(p1, accent), Some("red"));
        assert_eq!(pool.get_custom_prop(p1, bg), None);
        let p2 = pool.set_custom_prop(p1, bg, "blue");
        let p3 = pool.set_custom_prop(p2, accent, "green");
        assert_eq!(pool.get_custom_prop(p3, accent), Some("green"));
        assert_eq!(pool.get_custom_prop(p3, bg), Some("blue"));
        assert_eq!(pool.get_custom_prop(p2, accent), Some("red"));
        assert_eq!(pool.set_custom_prop(p2, accent, "green"), p3);
        assert_eq!(pool.set_custom_prop(p3, accent, "green"), p3);
    }

    #[test]
    fn inherited_custom_cache_roundtrips_and_clears() {
        let mut pool = StylePool::new();
        assert_eq!(pool.cached_inherited_custom_props(CustomPropsId(3)), None);
        pool.cache_inherited_custom_props(CustomPropsId(3), CustomPropsId(7));
        assert_eq!(
            pool.cached_inherited_custom_props(CustomPropsId(3)),
            Some(CustomPropsId(7))
        );
        pool.defer_custom_reset(CustomPropsId(3), CustomPropsId(1));
        assert_eq!(pool.deferred_custom_reset(CustomPropsId(3)), None);
        pool.defer_custom_reset(CustomPropsId(5), CustomPropsId(1));
        assert_eq!(pool.cached_inherited_custom_props(CustomPropsId(5)), None);
        assert_eq!(
            pool.deferred_custom_reset(CustomPropsId(5)),
            Some(CustomPropsId(1))
        );
        pool.release_lookup_tables();
        assert_eq!(pool.cached_inherited_custom_props(CustomPropsId(3)), None);
        assert_eq!(pool.deferred_custom_reset(CustomPropsId(5)), None);
    }

    #[test]
    fn custom_prop_parent_outside_the_pool_is_ignored() {
        let mut a = StylePool::new();
        let mut b = StylePool::new();
        let (x, y) = (b.intern_atom("--x"), b.intern_atom("--y"));
        let bad = a.set_custom_prop(CustomPropsId(0), x, "1");
        let head = b.set_custom_prop(bad, y, "2");
        assert_eq!(b.get_custom_prop(head, y), Some("2"));
        assert_eq!(b.get_custom_prop(head, x), None);
    }

    #[test]
    fn custom_prop_tombstones_shadow_and_allow_empty() {
        let mut pool = StylePool::new();
        let a = pool.intern_atom("--a");
        let b = pool.intern_atom("--b");
        let parent = pool.set_custom_prop(CustomPropsId(0), a, "red");
        let parent = pool.set_custom_prop(parent, b, "");
        let unset = pool.unset_custom_prop(parent, a);
        assert_eq!(pool.get_custom_prop(unset, a), None);
        assert_eq!(pool.get_custom_prop(unset, b), Some(""));
        assert_eq!(pool.unset_custom_prop(unset, a), unset);
    }

    #[test]
    fn custom_prop_atom_matches_the_text_path() {
        let mut pool = StylePool::new();
        let (a, b) = (pool.intern_atom("--a"), pool.intern_atom("--b"));
        let red = pool.custom_prop_values.intern("red");
        let blue = pool.custom_prop_values.intern("blue");
        let base = pool.set_custom_prop_id(CustomPropsId(0), a, red);
        assert_eq!(pool.custom_prop_atom(base, a), Some(red));
        assert_eq!(pool.set_custom_prop_id(base, a, red), base);
        assert_eq!(pool.set_custom_prop_id(CustomPropsId(0), a, red), base);
        assert_eq!(pool.set_custom_prop(CustomPropsId(0), a, "red"), base);
        let head = pool.set_custom_prop_id(base, b, red);
        let shadow = pool.set_custom_prop_id(head, a, blue);
        let tomb = pool.unset_custom_prop(head, b);
        let empty = pool.custom_prop_values.intern("");
        let set = pool.set_custom_prop_id(base, a, empty);
        assert_eq!(pool.custom_prop_atom(set, a), Some(AtomId::EMPTY));
        assert_eq!(pool.set_custom_prop(base, a, ""), set);
        for view in [false, true] {
            if view {
                pool.open_custom_prop_view(tomb);
            }
            for id in [CustomPropsId(0), head, shadow, tomb] {
                for name in [a, b] {
                    let atom = pool.custom_prop_atom(id, name);
                    let text = atom.map(|value| pool.custom_prop_values.resolve(value));
                    assert_eq!(pool.get_custom_prop(id, name), text);
                }
            }
        }
    }

    #[test]
    fn custom_prop_tainted_matches_the_value_lookup() {
        let mut pool = StylePool::new();
        let (a, b) = (pool.intern_atom("--a"), pool.intern_atom("--b"));
        let base = pool.set_custom_prop_tainted(CustomPropsId(0), a, "red", true);
        let head = pool.set_custom_prop(base, b, "blue");
        assert!(pool.custom_prop_tainted(base, a));
        assert!(!pool.custom_prop_tainted(head, b));
        let shadow = pool.set_custom_prop(head, a, "green");
        assert!(!pool.custom_prop_tainted(shadow, a));
        pool.open_custom_prop_view(head);
        assert!(pool.custom_prop_tainted(head, a));
        assert!(!pool.custom_prop_tainted(head, b));
        let mut deep = head;
        for _ in 0..80 {
            deep = pool.set_custom_prop(deep, b, "blue");
        }
        pool.open_custom_prop_view(CustomPropsId(0));
        assert!(pool.custom_prop_atom(deep, a).is_some());
        assert!(pool.custom_prop_atom(deep, a).is_some());
        assert!(pool.custom_prop_tainted(deep, a));
    }

    #[test]
    fn set_custom_prop_noop_preserves_id_and_table_size() {
        let mut pool = StylePool::new();
        let accent = pool.intern_atom("--accent");
        let base = pool.set_custom_prop(CustomPropsId(0), accent, "red");
        let before = pool.custom_props.items.len();
        assert_eq!(pool.set_custom_prop(base, accent, "red"), base);
        assert_eq!(pool.custom_props.items.len(), before);
    }

    #[test]
    fn custom_prop_cache_shares_sibling_entries() {
        let mut pool = StylePool::new();
        let accent = pool.intern_atom("--accent");
        let base = pool.set_custom_prop(CustomPropsId(0), accent, "red");
        let before = pool.custom_props.items.len();
        let blue = pool.set_custom_prop(base, accent, "blue");
        assert_eq!(pool.set_custom_prop(base, accent, "blue"), blue);
        assert_eq!(pool.custom_props.items.len(), before + 1);
        let tomb = pool.unset_custom_prop(base, accent);
        assert_eq!(pool.unset_custom_prop(base, accent), tomb);
        assert_eq!(pool.get_custom_prop(tomb, accent), None);
        assert_eq!(pool.custom_props.items.len(), before + 2);
    }

    #[test]
    fn open_custom_prop_view_gives_the_same_ids_and_values() {
        let (mut plain, mut viewed) = (StylePool::new(), StylePool::new());
        let names: Vec<AtomId> = (0..60)
            .map(|i| {
                let name = format!("--p{i}");
                assert_eq!(plain.intern_atom(&name), viewed.intern_atom(&name));
                viewed.intern_atom(&name)
            })
            .collect();
        let mut heads = vec![CustomPropsId(0)];
        let mut seed = 3u32;
        for step in 0..3000 {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let pick = (seed >> 8) as usize;
            let mut head = *heads.last().expect("head");
            if step % 100 == 0 {
                head = heads[pick % heads.len()];
                viewed.open_custom_prop_view(head);
            }
            let name = names[pick % names.len()];
            let value = ["red", "blue", "", "4px", "unset"][(seed >> 24) as usize % 5];
            let next = if value == "unset" {
                assert_eq!(
                    plain.unset_custom_prop(head, name),
                    viewed.unset_custom_prop(head, name)
                );
                plain.unset_custom_prop(head, name)
            } else {
                assert_eq!(
                    plain.set_custom_prop(head, name, value),
                    viewed.set_custom_prop(head, name, value)
                );
                plain.set_custom_prop(head, name, value)
            };
            heads.push(next);
            let old = heads[pick % heads.len()];
            for id in [next, head, old] {
                assert_eq!(
                    plain.get_custom_prop(id, name),
                    viewed.get_custom_prop(id, name)
                );
            }
        }
        assert_eq!(
            plain.custom_props.items.len(),
            viewed.custom_props.items.len()
        );
    }

    #[test]
    fn custom_prop_override_then_unset_restores_parent_view() {
        let mut pool = StylePool::new();
        let a = pool.intern_atom("--a");
        let base = pool.set_custom_prop(CustomPropsId(0), a, "red");
        let override_id = pool.set_custom_prop(base, a, "green");
        assert_eq!(pool.get_custom_prop(override_id, a), Some("green"));
        let unset = pool.unset_custom_prop(override_id, a);
        assert_eq!(pool.get_custom_prop(unset, a), None);
        assert_eq!(pool.get_custom_prop(override_id, a), Some("green"));
        assert_eq!(pool.get_custom_prop(base, a), Some("red"));
        assert_eq!(pool.unset_custom_prop(unset, a), unset);
    }

    #[test]
    fn custom_prop_entries_share_value_atoms() {
        let mut pool = StylePool::new();
        let a = pool.intern_atom("--a");
        let b = pool.intern_atom("--b");
        assert!(std::mem::size_of::<CustomPropsEntry>() <= 16);
        let head = pool.set_custom_prop(CustomPropsId(0), a, "red");
        let head = pool.set_custom_prop(head, b, "red");
        assert_eq!(pool.get_custom_prop(head, a), Some("red"));
        assert_eq!(pool.get_custom_prop(head, b), Some("red"));
        assert_eq!(pool.custom_prop_values.len(), 2);
        let empty = pool.set_custom_prop(head, b, "");
        assert_eq!(pool.get_custom_prop(empty, b), Some(""));
        assert_eq!(pool.get_custom_prop(empty, a), Some("red"));
    }

    #[test]
    fn fresh_pool_matches_an_empty_atom_table() {
        let mut pool = StylePool::new();
        assert_eq!(pool.lookup_atom(""), Some(AtomId::EMPTY));
        assert_eq!(pool.lookup_atom("--a"), None);
        assert_eq!(pool.atom_text(AtomId::EMPTY), "");
        assert_eq!(pool.atom_text(AtomId(9)), "");
        assert_eq!(pool.custom_prop_text_bytes(), 0);
        assert_eq!(pool.custom_prop_values.len(), 1);
        assert_eq!(pool.intern_atom(""), AtomId::EMPTY);
        assert_eq!(pool.intern_atom("--a"), AtomId(1));
        assert_eq!(pool.lookup_atom("--a"), Some(AtomId(1)));
    }

    fn checkpoint_heads(index: &CustomPropIndex) -> usize {
        index
            .checkpoints
            .keys()
            .filter(|(_, name)| *name == AtomId::EMPTY)
            .count()
    }

    #[test]
    fn checkpoints_build_lazily_for_hot_deep_chains() {
        let mut pool = StylePool::new();
        let mut head = CustomPropsId(0);
        let mut names = Vec::new();
        for index in 0..64u32 {
            let name = pool.intern_atom(&format!("--var-{index}"));
            names.push(name);
            head = pool.set_custom_prop(head, name, format!("value-{index}"));
        }
        assert!(pool.custom_prop_index.borrow().checkpoints.is_empty());
        let oldest = names[0];
        assert_eq!(pool.get_custom_prop(head, oldest), Some("value-0"));
        assert!(pool.custom_prop_index.borrow().checkpoints.is_empty());
        assert_eq!(pool.get_custom_prop(head, oldest), Some("value-0"));
        assert_eq!(checkpoint_heads(&pool.custom_prop_index.borrow()), 1);
        let missing = pool.intern_atom("--missing");
        assert_eq!(pool.get_custom_prop(head, missing), None);
        assert_eq!(checkpoint_heads(&pool.custom_prop_index.borrow()), 1);
        let child = pool.set_custom_prop(head, missing, "child");
        assert_eq!(pool.get_custom_prop(child, oldest), Some("value-0"));
        assert_eq!(pool.get_custom_prop(child, missing), Some("child"));
        assert_eq!(checkpoint_heads(&pool.custom_prop_index.borrow()), 1);
    }

    #[test]
    fn serializes_standard_and_custom_properties() {
        let mut pool = StylePool::new();
        let initial = StyleId::INITIAL;
        let cases = [
            ("display", "inline"),
            ("width", "auto"),
            ("font-size", "16px"),
            ("line-height", "normal"),
            ("z-index", "auto"),
            ("color", "rgb(0, 0, 0)"),
            ("background-color", "rgba(0, 0, 0, 0)"),
            ("opacity", "1"),
            ("visibility", "visible"),
            ("flex-direction", "row"),
            ("overflow-x", "visible"),
            ("margin-top", "0px"),
            ("border-top-style", "none"),
            ("outline-color", "rgb(0, 0, 0)"),
        ];
        for (name, expected) in cases {
            assert_eq!(
                pool.serialize_property(initial, name).as_deref(),
                Some(expected),
                "{name}"
            );
        }
        assert_eq!(pool.serialize_property(initial, "unknown-prop"), None);

        let mut style = pool.inherit_from(initial);
        style.display = DisplayMode::Flex;
        style.width = LengthPctAuto::Calc {
            px: 10.0,
            pct: 50.0,
        };
        let accent = pool.intern_atom("--accent");
        style.custom_props = pool.set_custom_prop(CustomPropsId(0), accent, "rebeccapurple");
        style.paint = pool.intern_paint(PaintStyle {
            color: ColorRef::from_rgba8(Rgba8::rgba(255, 0, 0, 128)),
            ..PaintStyle::default()
        });
        let id = pool.intern_box(style);
        let cases = [
            ("display", "flex"),
            ("width", "calc(50% + 10px)"),
            ("color", "rgba(255, 0, 0, 0.5)"),
            ("--accent", "rebeccapurple"),
            ("DISPLAY", "flex"),
        ];
        for (name, expected) in cases {
            assert_eq!(
                pool.serialize_property(id, name).as_deref(),
                Some(expected),
                "{name}"
            );
        }
    }

    #[test]
    fn cold_pools_defer_hash_tables_until_non_initial_values() {
        let mut pool = StylePool::new();
        assert_eq!(pool.intern_ext(ExtStyle::default()), ExtId(0));
        assert!(pool.cold.is_none());
        let fonts = pool.intern_font_families(vec!["Arial".to_owned()]);
        assert_ne!(fonts, FontFamilyId(0));
        let Some(cold) = pool.cold.as_ref() else {
            panic!("font family interning must allocate cold pools");
        };
        assert!(cold.grids.slots.is_empty());
        assert!(cold.effects.slots.is_empty());
        assert!(cold.exts.inner.slots.is_empty());
        assert!(!cold.font_families.slots.is_empty());
        assert_eq!(pool.font_families(fonts), ["Arial".to_owned()].as_slice());
    }

    #[test]
    fn pool_atom_tables_skip_ci_hashes_and_keep_ext_initials() {
        let mut pool = StylePool::new();
        let name = pool.intern_atom("--accent");
        let head = pool.set_custom_prop(CustomPropsId(0), name, "red");
        let atoms = pool.atoms.0.as_ref().expect("atom table");
        assert!(atoms.ci_hashes().is_empty());
        let values = pool.custom_prop_values.0.as_ref().expect("value table");
        assert!(values.ci_hashes().is_empty());
        pool.cache_ext_initial(PropertyId::Isolation, ExtValue::Keyword("isolate"));
        pool.release_lookup_tables();
        assert_eq!(pool.get_custom_prop(head, name), Some("red"));
        assert_eq!(pool.lookup_atom("--accent"), Some(name));
        assert_eq!(pool.set_custom_prop(CustomPropsId(0), name, "red"), head);
        assert_eq!(
            pool.ext_initial_cached(PropertyId::Isolation),
            Some(ExtValue::Keyword("isolate"))
        );
    }

    #[test]
    fn release_lookup_tables_preserves_and_reinterns() {
        let mut pool = StylePool::new();
        let accent = pool.intern_atom("--accent");
        let custom = pool.set_custom_prop(CustomPropsId(0), accent, "red");
        let rare = RareLayout {
            inset: [LengthPctAuto::Px(3.0); 4],
            ..RareLayout::default()
        };
        let rare_id = pool.intern_rare_layout(rare);
        let paint = PaintStyle {
            color: ColorRef::from_rgba8(Rgba8::rgba(1, 2, 3, 255)),
            ..PaintStyle::default()
        };
        let paint_id = pool.intern_paint(paint);
        let ext = ExtStyle(Box::new([(
            PropertyId::Isolation,
            ExtValue::Keyword("isolate"),
        )]));
        let ext_id = pool.intern_ext(ext.clone());
        let fonts = vec!["Arial".to_owned()];
        let fonts_id = pool.intern_font_families(fonts.clone());
        let grid = grid::GridStyle::default();
        let grid_id = pool.intern_grid(grid.clone());
        let effects = effects_with_blur(2.0);
        let effects_id = pool.intern_effects(effects.clone());
        let mut boxed = pool.inherit_from(StyleId::INITIAL);
        boxed.display = DisplayMode::Block;
        boxed.custom_props = custom;
        boxed.rare_layout = rare_id;
        boxed.padding = [LengthPct::Px(3.0); 4];
        boxed.paint = paint_id;
        boxed.ext = ext_id;
        let box_id = pool.intern_box(boxed);
        pool.release_lookup_tables();
        assert!(pool.custom_props.slots.is_empty());
        assert_eq!(pool.get(box_id).display, DisplayMode::Block);
        assert_eq!(pool.get(box_id).padding, [LengthPct::Px(3.0); 4]);
        assert_eq!(
            pool.paint(paint_id).color,
            ColorRef::from_rgba8(Rgba8::rgba(1, 2, 3, 255))
        );
        assert_eq!(pool.ext_style(ext_id), &ext);
        assert_eq!(pool.font_families(fonts_id), &fonts[..]);
        assert_eq!(pool.grid(grid_id), &grid);
        assert_eq!(pool.effects(effects_id), &effects);
        assert_eq!(pool.get_custom_prop(custom, accent), Some("red"));
        assert_eq!(
            pool.serialize_property(box_id, "--accent").as_deref(),
            Some("red")
        );
        assert_eq!(pool.lookup_atom("--accent"), Some(accent));
        assert_eq!(pool.intern_atom("--accent"), accent);
        assert_eq!(pool.intern_box(boxed), box_id);
        assert_eq!(pool.intern_rare_layout(rare), rare_id);
        assert_eq!(pool.intern_paint(paint), paint_id);
        assert_eq!(pool.intern_ext(ext), ext_id);
        assert_eq!(pool.intern_font_families(fonts), fonts_id);
        assert_eq!(pool.intern_grid(grid.clone()), grid_id);
        assert_eq!(pool.intern_effects(effects.clone()), effects_id);
        assert_eq!(
            pool.set_custom_prop(CustomPropsId(0), accent, "red"),
            custom
        );
        let custom2 = pool.set_custom_prop(CustomPropsId(0), accent, "blue");
        assert_ne!(custom2, custom);
        assert_eq!(pool.get_custom_prop(custom2, accent), Some("blue"));
    }

    #[test]
    fn full_color_table_survives_release() {
        let mut pool = StylePool::new();
        let color = Color::from_options(
            crate::values::color::ColorSpace::Oklch,
            [Some(0.6), Some(0.2), Some(120.0)],
            Some(1.0),
        );
        let id = pool.intern_color(color);
        assert!(id.is_full());
        assert_eq!(pool.color_table_len(), 1);
        assert_eq!(pool.intern_color(color), id);
        assert_eq!(pool.color(id), color);
        pool.release_lookup_tables();
        assert_eq!(pool.color(id), color);
        assert_eq!(pool.color_table_len(), 1);
        assert_eq!(pool.intern_color(color), id);
    }

    #[test]
    fn color_refs_never_collide_with_current_or_indices() {
        let mut pool = StylePool::new();
        let inputs = [
            [255, 255, 0, 0],
            [0, 0, 255, 255],
            [0, 255, 255, 0],
            [0, 255, 255, 0],
            [0, 0, 5, 0],
            [0, 5, 0, 0],
        ];
        let mut refs = Vec::new();
        for rgba in inputs {
            let color = Color::from_rgba8(rgba);
            let color_ref = pool.intern_color(color);
            assert!(!color_ref.is_current(), "{rgba:?}");
            assert_eq!(pool.color_rgba8(color_ref), Rgba8(rgba), "{rgba:?}");
            let mut out = String::new();
            pool.write_color(color_ref, &mut out);
            let mut expected = String::new();
            color.write(&mut expected);
            assert_eq!(out, expected, "{rgba:?}");
            refs.push(color_ref);
        }
        assert_eq!(refs[2], refs[3]);
        for (index, left) in refs.iter().enumerate() {
            for right in &refs[index + 1..] {
                if left != right {
                    assert_ne!(pool.color_rgba8(*left), pool.color_rgba8(*right));
                }
            }
        }
        assert_eq!(pool.color_table_len(), 4);
    }

    #[test]
    fn equal_colors_share_refs_and_full_table_falls_back() {
        let mut pool = StylePool::new();
        let color = Color::from_options(
            crate::values::color::ColorSpace::Oklch,
            [Some(0.6), Some(0.2), Some(120.0)],
            Some(1.0),
        );
        let first = pool.intern_color(color);
        assert!(first.is_full());
        assert_eq!(pool.intern_color(color), first);
        let other = Color::from_options(
            crate::values::color::ColorSpace::Oklch,
            [Some(0.5), Some(0.2), Some(120.0)],
            Some(1.0),
        );
        assert_ne!(pool.intern_color(other), first);
        let filled = Color::from_rgba8([0, 1, 1, 0]);
        let limit = pool.color_table_len() + 1;
        let stored = pool.intern_full_color_with_limit(filled, limit);
        assert!(stored.is_full());
        assert_eq!(pool.color_table_len(), limit);
        assert_eq!(pool.intern_full_color_with_limit(filled, limit), stored);
        assert_eq!(pool.intern_full_color_with_limit(color, limit), first);
        let overflow = Color::from_options(
            crate::values::color::ColorSpace::Oklch,
            [Some(0.4), Some(0.1), Some(60.0)],
            Some(1.0),
        );
        let expected = Rgba8(overflow.to_rgba8());
        let fallback = pool.intern_full_color_with_limit(overflow, limit);
        assert!(!fallback.is_full());
        assert!(!fallback.is_current());
        assert_eq!(fallback, ColorRef::from_rgba8(expected));
        assert_eq!(pool.color_rgba8(fallback), expected);
        assert_eq!(pool.color(fallback), Color::from_rgba8(expected.0));
    }

    #[test]
    fn full_table_fallback_avoids_reserved_patterns() {
        let mut pool = StylePool::new();
        let limit = 1;
        let filled = Color::from_rgba8([0, 1, 1, 0]);
        assert!(pool.intern_full_color_with_limit(filled, limit).is_full());
        assert_eq!(pool.color_table_len(), 1);
        let reserved = Color::srgb_legacy(0, 255, 255, 0.001);
        assert_eq!(reserved.to_rgba8(), [0, 255, 255, 0]);
        assert!(!ColorRef::can_inline(Rgba8(reserved.to_rgba8())));
        assert_eq!(
            pool.intern_full_color_with_limit(reserved, limit),
            ColorRef::TRANSPARENT
        );
        let ordinary = Color::srgb_legacy(0, 0, 0, 0.293);
        let fallback = pool.intern_full_color_with_limit(ordinary, limit);
        assert_eq!(fallback, ColorRef::from_rgba8(Rgba8(ordinary.to_rgba8())));
        assert!(!fallback.is_full());
        assert!(!fallback.is_current());
        assert_eq!(pool.color_table_len(), 1);
    }

    fn deep_chain(pool: &mut StylePool, len: usize) -> (CustomPropsId, Vec<AtomId>) {
        let names: Vec<AtomId> = (0..len)
            .map(|i| pool.intern_atom(&format!("--chain-{i}")))
            .collect();
        let mut head = CustomPropsId(0);
        for (i, &name) in names.iter().enumerate() {
            head = pool.set_custom_prop(head, name, format!("v{i}"));
        }
        (head, names)
    }

    #[test]
    fn checkpoints_stop_growing_at_the_entry_cap() {
        let mut pool = StylePool::new();
        let (base, chain) = deep_chain(&mut pool, 64);
        let probe = pool.intern_atom("--absent");
        let mut heads = Vec::new();
        for i in 0..1200 {
            let mut head = base;
            let val = format!("b{i}");
            for &cname in &chain[1..] {
                head = pool.set_custom_prop(head, cname, &val);
            }
            let name = pool.intern_atom(&format!("--head-{i}"));
            head = pool.set_custom_prop(head, name, format!("h{i}"));
            assert_eq!(pool.get_custom_prop(head, probe), None);
            assert_eq!(pool.get_custom_prop(head, probe), None);
            heads.push((head, name, i));
        }
        let (capped_len, capped_entries) = {
            let index = pool.custom_prop_index.borrow();
            assert!(!index.checkpoints.is_empty());
            assert!(index.checkpoint_entries <= MAX_CHECKPOINT_ENTRIES);
            (checkpoint_heads(&index), index.checkpoint_entries)
        };
        assert!(capped_len < heads.len());
        for i in 1200..1264 {
            let mut head = base;
            let val = format!("b{i}");
            for &cname in &chain[1..] {
                head = pool.set_custom_prop(head, cname, &val);
            }
            let name = pool.intern_atom(&format!("--head-{i}"));
            head = pool.set_custom_prop(head, name, format!("h{i}"));
            assert_eq!(pool.get_custom_prop(head, probe), None);
            assert_eq!(pool.get_custom_prop(head, probe), None);
        }
        {
            let index = pool.custom_prop_index.borrow();
            assert_eq!(checkpoint_heads(&index), capped_len);
            assert_eq!(index.checkpoint_entries, capped_entries);
        }
        for &(head, name, i) in &heads {
            assert_eq!(pool.get_custom_prop(head, chain[0]), Some("v0"));
            assert_eq!(
                pool.get_custom_prop(head, name),
                Some(format!("h{i}").as_str())
            );
        }
    }

    #[test]
    fn release_lookup_tables_freezes_checkpoint_growth() {
        let mut pool = StylePool::new();
        let (base, chain) = deep_chain(&mut pool, 64);
        let probe = pool.intern_atom("--absent");
        let head_name = pool.intern_atom("--head");
        let head = pool.set_custom_prop(base, head_name, "hv");
        assert_eq!(pool.get_custom_prop(head, probe), None);
        assert_eq!(pool.get_custom_prop(head, probe), None);
        assert!(!pool.custom_prop_index.borrow().checkpoints.is_empty());
        pool.release_lookup_tables();
        {
            let index = pool.custom_prop_index.borrow();
            assert!(index.checkpoints_frozen);
            assert!(index.checkpoints.is_empty());
            assert!(index.deep_walks.is_empty());
            assert_eq!(index.checkpoint_entries, 0);
            assert_eq!(index.checkpoints.capacity(), 0);
            assert_eq!(index.deep_walks.capacity(), 0);
        }
        assert_eq!(pool.inherited_custom_cache.capacity(), 0);
        for _ in 0..4 {
            assert_eq!(pool.get_custom_prop(head, chain[0]), Some("v0"));
            assert_eq!(pool.get_custom_prop(head, probe), None);
        }
        let index = pool.custom_prop_index.borrow();
        assert!(index.checkpoints.is_empty());
        assert_eq!(index.checkpoints.capacity(), 0);
        assert!(index.deep_walks.is_empty());
        assert_eq!(index.deep_walks.capacity(), 0);
        assert_eq!(index.checkpoint_entries, 0);
    }
}
