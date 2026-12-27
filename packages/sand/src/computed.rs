// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Arena-backed computed style pool with structural dedup and copy-on-write chains.

use std::cell::RefCell;
use std::hash::{Hash, Hasher};
use std::sync::OnceLock;

use rustc_hash::{FxHashMap, FxHasher};

use crate::atom::{AtomId, AtomTable};
use crate::limits::{MAX_EXPANDED_TEXT_PER_PASS, MAX_VAR_PRODUCED_PER_PASS};
use crate::properties::ext::ExtValue;
use crate::properties::{property_meta, PropertyId};
use crate::values::calc::CalcNode;

pub mod bg_filters;
pub mod grid;
pub(crate) mod serialize;
pub mod shadows_transforms;
pub mod shapes;
mod svg_path;
pub(crate) mod types;

pub use types::*;

/// Maximum number of chain links walked when resolving a custom property.
const MAX_CUSTOM_PROP_WALK: usize = 4096;

/// Chain steps walked before a lookup may build a checkpoint for its start id.
const CHECKPOINT_WALK_STEPS: usize = 32;

/// Deep walks a chain head needs before its checkpoint map is built.
const CHECKPOINT_HOT_WALKS: u8 = 2;

/// Total checkpoint entries kept across all heads before checkpoints stop growing.
const MAX_CHECKPOINT_ENTRIES: usize = 65_536;

/// Deep-walk counter slots; heads at or past this id are never tracked.
const MAX_DEEP_WALK_SLOTS: usize = MAX_CHECKPOINT_ENTRIES;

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
    CalcExprId
);

#[inline(never)]
fn hash_item<T: Hash>(value: &T) -> u32 {
    let mut hasher = FxHasher::default();
    value.hash(&mut hasher);
    hasher.finish() as u32
}

pub(crate) fn only_transforms(fx: &EffectsStyle) -> bool {
    fx.box_shadows.is_empty()
        && fx.text_shadows.is_empty()
        && fx.filters.is_empty()
        && fx.background_images.is_empty()
        && fx.clip_path.is_none()
}

/// Canonicalize a value on a cold path without inlining its field checks.
#[cold]
#[inline(never)]
fn canonicalize<T>(value: T, canonical: fn(T) -> T) -> T {
    canonical(value)
}

/// Current value of every custom property at one chain head, indexed by name.
/// Chain links never change, so the view is right whenever the asked id is `head`.
#[derive(Clone, Debug, Default)]
struct CustomPropView {
    head: CustomPropsId,
    epoch: u32,
    slots: Vec<(u32, u32)>,
}

/// Pack a view slot value: zero is no value, else the atom index plus one.
#[inline]
fn pack_view_value(value: Option<AtomId>) -> u32 {
    match value {
        Some(atom) => atom.as_u32() + 1,
        None => 0,
    }
}

#[inline]
fn unpack_view_value(packed: u32) -> Option<AtomId> {
    match packed {
        0 => None,
        other => Some(AtomId(other - 1)),
    }
}

impl CustomPropView {
    /// `None` when the view is not at `id`; `Some(None)` when the property has no value there.
    fn get(&self, id: CustomPropsId, name: AtomId) -> Option<Option<AtomId>> {
        if self.epoch == 0 || self.head != id {
            return None;
        }
        match self.slots.get(name.as_u32() as usize) {
            Some(&(epoch, packed)) if epoch == self.epoch => Some(unpack_view_value(packed)),
            _ => Some(None),
        }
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
    fn fill(&mut self, name: AtomId, value: Option<AtomId>) {
        let epoch = self.epoch;
        let packed = pack_view_value(value);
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
    ) {
        if self.epoch == 0 || self.head != parent {
            return;
        }
        *self.slot(name) = (self.epoch, pack_view_value(value));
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
    _id: std::marker::PhantomData<Id>,
}

impl<T: Clone + Eq + Hash, Id: PoolIndex> Interner<T, Id> {
    /// Build an interner with a static initial item and no storage until first use.
    fn with_initial_lazy(initial: &'static T) -> Self {
        Self {
            initial,
            items: Vec::new(),
            slots: HashSlots { slots: Vec::new() },
            _id: std::marker::PhantomData,
        }
    }

    #[inline(never)]
    fn intern(&mut self, value: T) -> Id {
        if self.slots.is_empty() && *self.initial == value {
            return Id::from_index(0);
        }
        self.ensure_slots();
        let hash = hash_item(&value);
        if let Some(id) = self.lookup_id(hash, &value) {
            return id;
        }
        self.push_new(value, hash)
    }

    #[inline(never)]
    fn intern_ref(&mut self, value: &T) -> Id {
        if self.slots.is_empty() && self.initial == value {
            return Id::from_index(0);
        }
        self.ensure_slots();
        let hash = hash_item(value);
        if let Some(id) = self.lookup_id(hash, value) {
            return id;
        }
        self.push_new(value.clone(), hash)
    }

    fn get(&self, id: Id) -> &T {
        self.items.get(id.index()).unwrap_or(self.initial)
    }

    /// Id of an interned value without growing the lookup table.
    fn lookup(&self, value: &T) -> Option<Id> {
        if self.slots.is_empty() && *self.initial == *value {
            return Some(Id::from_index(0));
        }
        self.lookup_id(hash_item(value), value)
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

    #[cold]
    #[inline(never)]
    fn push_new(&mut self, value: T, hash: u32) -> Id {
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

impl<T: Clone + Eq + Hash, Id: PoolIndex> InheritedInterner<T, Id> {
    fn with_initial_lazy(initial: &'static T) -> Self {
        Self {
            inner: Interner::with_initial_lazy(initial),
            inherited: Vec::new(),
        }
    }

    #[inline(never)]
    fn intern(&mut self, value: T, project: fn(T) -> T) -> Id {
        self.inner.ensure_slots();
        let hash = hash_item(&value);
        if let Some(id) = self.inner.lookup_id(hash, &value) {
            return id;
        }
        self.intern_new(value, hash, project)
    }

    #[cold]
    #[inline(never)]
    fn intern_new(&mut self, value: T, hash: u32, project: fn(T) -> T) -> Id {
        let projection = project(value.clone());
        let inherited = if projection == value {
            None
        } else {
            Some(self.intern(projection, project))
        };
        let id = self.inner.push_new(value, hash);
        if self.inherited.is_empty() {
            self.inherited.push(Id::from_index(0));
        }
        self.inherited.push(inherited.unwrap_or(id));
        id
    }

    fn get(&self, id: Id) -> &T {
        self.inner.get(id)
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
const _: () = assert!(std::mem::size_of::<Interner<ComputedBox, StyleId>>() == 56);

static INITIAL_EXT: OnceLock<ExtStyle> = OnceLock::new();
static INITIAL_GRID: OnceLock<grid::GridStyle> = OnceLock::new();
static INITIAL_EFFECTS: OnceLock<EffectsStyle> = OnceLock::new();
const INITIAL_FONT_FAMILY: &[String] = &[];
static INITIAL_FONT_FAMILY_NAMES: Vec<String> = Vec::new();
static INITIAL_CALC: CalcNode = CalcNode::Linear { px: 0.0, pct: 0.0 };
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

/// Rarely used interners, allocated on first non-initial value.
#[derive(Clone, Debug)]
struct ColdPools {
    exts: InheritedInterner<ExtStyle, ExtId>,
    font_families: Interner<Vec<String>, FontFamilyId>,
    grids: Interner<grid::GridStyle, GridStyleId>,
    effects: Interner<EffectsStyle, EffectsStyleId>,
    calc_exprs: Interner<CalcNode, CalcExprId>,
}

impl ColdPools {
    fn new() -> Self {
        Self {
            exts: InheritedInterner::with_initial_lazy(initial_ext()),
            font_families: Interner::with_initial_lazy(&INITIAL_FONT_FAMILY_NAMES),
            grids: Interner::with_initial_lazy(initial_grid()),
            effects: Interner::with_initial_lazy(initial_effects()),
            calc_exprs: Interner::with_initial_lazy(&INITIAL_CALC),
        }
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
            .get_or_insert_with(|| Box::new(AtomTable::new()))
            .intern(value)
    }

    fn resolve(&self, id: AtomId) -> &str {
        self.0.as_ref().map_or("", |table| table.resolve(id))
    }

    fn byte_len(&self) -> usize {
        self.0.as_ref().map_or(0, |table| table.byte_len())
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

/// Per-document style pool; every interned index 0 is the CSS initial value.
#[derive(Clone, Debug)]
pub struct StylePool {
    boxes: Interner<ComputedBox, StyleId>,
    rares: InheritedInterner<RareLayout, RareLayoutId>,
    paints: InheritedInterner<PaintStyle, PaintStyleId>,
    custom_props: Interner<CustomPropsEntry, CustomPropsId>,
    custom_prop_values: LazyAtomTable,
    custom_prop_index: RefCell<CustomPropIndex>,
    custom_prop_view: CustomPropView,
    expanded_kept_bytes: usize,
    var_produced_bytes: usize,
    expanded_kept_limit: usize,
    var_produced_limit: usize,
    pub(crate) root_line_height: f32,
    inherited_custom_cache: Vec<u32>,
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
            custom_prop_index: RefCell::new(CustomPropIndex::default()),
            custom_prop_view: CustomPropView::default(),
            expanded_kept_bytes: 0,
            var_produced_bytes: 0,
            expanded_kept_limit: MAX_EXPANDED_TEXT_PER_PASS,
            var_produced_limit: MAX_VAR_PRODUCED_PER_PASS,
            root_line_height: 19.2,
            inherited_custom_cache: Vec::new(),
            ext_initials: RefCell::new(FxHashMap::default()),
            cold: None,
            atoms: LazyAtomTable::default(),
            transform_scratch: Vec::new(),
        }
    }

    #[inline]
    pub fn initial_id(&self) -> StyleId {
        StyleId::INITIAL
    }

    pub fn get(&self, id: StyleId) -> &ComputedBox {
        self.boxes.get(id)
    }

    pub fn rare_layout(&self, id: RareLayoutId) -> &RareLayout {
        self.rares.get(id)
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
    }

    pub fn intern_box(&mut self, style: ComputedBox) -> StyleId {
        self.intern_box_ref(&style)
    }

    pub fn intern_box_ref(&mut self, style: &ComputedBox) -> StyleId {
        if style.is_canonical() {
            return self.boxes.intern_ref(style);
        }
        self.boxes
            .intern(canonicalize(*style, ComputedBox::canonical))
    }

    pub fn intern_rare_layout(&mut self, rare: RareLayout) -> RareLayoutId {
        let rare = if rare.is_canonical() {
            rare
        } else {
            canonicalize(rare, RareLayout::canonical)
        };
        self.rares.intern(rare, RareLayout::inherited_projection)
    }

    pub fn intern_paint(&mut self, paint: PaintStyle) -> PaintStyleId {
        let paint = if paint.is_canonical() {
            paint
        } else {
            canonicalize(paint, PaintStyle::canonical)
        };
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
        self.cold_pools().font_families.intern(names)
    }

    pub fn intern_grid(&mut self, value: grid::GridStyle) -> GridStyleId {
        if self.cold.is_none() && value == *initial_grid() {
            return GridStyleId(0);
        }
        self.cold_pools().grids.intern(value)
    }

    pub fn intern_effects(&mut self, value: EffectsStyle) -> EffectsStyleId {
        if self.cold.is_none() && value == *initial_effects() {
            return EffectsStyleId(0);
        }
        self.cold_pools().effects.intern(value)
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
        self.cold_pools().calc_exprs.intern(expr)
    }

    pub fn resolve_calc_expr(&self, id: CalcExprId, basis_px: f32) -> f32 {
        match &self.cold {
            Some(cold) => cold.calc_exprs.get(id).resolve(basis_px),
            None => 0.0,
        }
    }

    cold_getter! {
        pub(crate) fn calc_expr(CalcExprId) -> CalcNode = calc_exprs, &INITIAL_CALC;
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
            cold.calc_exprs.release_lookup();
        }
        self.atoms.release_lookup();
        self.custom_prop_values.release_lookup();
    }

    pub fn set_custom_prop(
        &mut self,
        parent: CustomPropsId,
        name: AtomId,
        value: impl AsRef<str>,
    ) -> CustomPropsId {
        let value = value.as_ref();
        let viewed = self.custom_prop_view.get(parent, name);
        if viewed.is_some_and(|current| self.custom_prop_value(current) == Some(value)) {
            return parent;
        }
        let value_id = self.custom_prop_values.intern(value);
        self.set_custom_prop_id(parent, name, value_id)
    }

    /// Total UTF-8 bytes of distinct custom property values interned for the document.
    pub fn custom_prop_text_bytes(&self) -> usize {
        self.custom_prop_values.byte_len()
    }

    /// Reset the per-style-pass expansion counters.
    pub(crate) fn reset_pass_counters(&mut self) {
        self.expanded_kept_bytes = 0;
        self.var_produced_bytes = 0;
    }

    /// Set small per-pass limits for tests.
    #[cfg(test)]
    pub(crate) fn set_pass_limits(&mut self, kept: usize, produced: usize) {
        self.expanded_kept_limit = kept;
        self.var_produced_limit = produced;
    }

    /// Charge text produced by var() to the style pass; false when over its limit.
    pub(crate) fn charge_var_produced(&mut self, bytes: usize) -> bool {
        let next = self.var_produced_bytes.saturating_add(bytes);
        if next > self.var_produced_limit {
            self.var_produced_bytes = self.var_produced_limit.saturating_add(1);
            return false;
        }
        self.var_produced_bytes = next;
        true
    }

    /// Set a substituted custom property value within the per-pass kept-text limit.
    pub(crate) fn try_set_expanded_custom_prop(
        &mut self,
        parent: CustomPropsId,
        name: AtomId,
        value: impl AsRef<str>,
    ) -> Option<CustomPropsId> {
        let value = value.as_ref();
        let viewed = self.custom_prop_view.get(parent, name);
        if viewed.is_some_and(|current| self.custom_prop_value(current) == Some(value)) {
            return Some(parent);
        }
        if self.custom_prop_values.get(value).is_none() {
            let next = self.expanded_kept_bytes.saturating_add(value.len());
            if next > self.expanded_kept_limit {
                self.expanded_kept_bytes = self.expanded_kept_limit.saturating_add(1);
                return None;
            }
            self.expanded_kept_bytes = next;
        }
        Some(self.set_custom_prop(parent, name, value))
    }

    /// Set a custom property whose value text is already interned as `value_id`.
    pub(crate) fn set_custom_prop_id(
        &mut self,
        parent: CustomPropsId,
        name: AtomId,
        value_id: AtomId,
    ) -> CustomPropsId {
        let viewed = self.custom_prop_view.get(parent, name);
        if viewed.is_some_and(|current| current == Some(value_id)) {
            return parent;
        }
        if let Some(id) = self.cached_custom_prop(parent, name, Some(value_id)) {
            self.custom_prop_view
                .advance(parent, id, name, Some(value_id));
            return id;
        }
        if viewed.is_none() && self.custom_prop_atom(parent, name) == Some(value_id) {
            return parent;
        }
        self.push_custom_prop(parent, name, Some(value_id))
    }

    /// Intern a new custom property link, cache it, and advance the view.
    fn push_custom_prop(
        &mut self,
        parent: CustomPropsId,
        name: AtomId,
        value: Option<AtomId>,
    ) -> CustomPropsId {
        let id = self.custom_props.intern(CustomPropsEntry {
            parent,
            name,
            value,
        });
        self.custom_prop_view.advance(parent, id, name, value);
        id
    }

    /// Shadow an inherited custom property with a tombstone that stops the walk.
    pub fn unset_custom_prop(&mut self, parent: CustomPropsId, name: AtomId) -> CustomPropsId {
        if let Some(id) = self.cached_custom_prop(parent, name, None) {
            self.custom_prop_view.advance(parent, id, name, None);
            return id;
        }
        if self.custom_prop_atom(parent, name).is_none() {
            return parent;
        }
        self.push_custom_prop(parent, name, None)
    }

    /// Prepare for setting many properties on `id`, so that each one does not walk the chain.
    pub(crate) fn open_custom_prop_view(&mut self, id: CustomPropsId) {
        let view = &mut self.custom_prop_view;
        if view.epoch != 0 && view.head == id {
            return;
        }
        view.restart(id);
        let mut current = id;
        for _ in 0..MAX_CUSTOM_PROP_WALK {
            if current.0 == 0 {
                break;
            }
            let entry = self.custom_props.get(current);
            view.fill(entry.name, entry.value);
            current = entry.parent;
        }
    }

    /// Id of an already interned link for this triple, without touching the chain.
    fn cached_custom_prop(
        &self,
        parent: CustomPropsId,
        name: AtomId,
        value: Option<AtomId>,
    ) -> Option<CustomPropsId> {
        self.custom_props.lookup(&CustomPropsEntry {
            parent,
            name,
            value,
        })
    }

    fn custom_prop_value(&self, value: Option<AtomId>) -> Option<&str> {
        let atom = value?;
        Some(self.custom_prop_values.resolve(atom))
    }

    pub fn cached_inherited_custom_props(&self, parent: CustomPropsId) -> Option<CustomPropsId> {
        match self.inherited_custom_cache.get(parent.index()) {
            Some(&value) if value != u32::MAX => Some(CustomPropsId(value)),
            _ => None,
        }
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
        if id.0 == 0 {
            return None;
        }
        if let Some(value) = self.custom_prop_view.get(id, name) {
            return value;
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
            while current.0 != 0 && steps < MAX_CUSTOM_PROP_WALK {
                if use_cp {
                    if let Some(&entry_id) = index.checkpoints.get(&(current, name)) {
                        let entry = items.get(entry_id.index())?;
                        return entry.value;
                    }
                    if at_head
                        && index
                            .checkpoints
                            .get(&(current, AtomId::EMPTY))
                            .is_some_and(|base| base.0 == 0)
                    {
                        return None;
                    }
                }
                at_head = false;
                let entry = items.get(current.index())?;
                if entry.name == name {
                    return entry.value;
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
            return self.checkpoint_atom(id, name);
        }
        while current.0 != 0 && steps < MAX_CUSTOM_PROP_WALK {
            let entry = items.get(current.index())?;
            if entry.name == name {
                return entry.value;
            }
            current = entry.parent;
            steps += 1;
        }
        None
    }

    fn checkpoint_atom(&self, id: CustomPropsId, name: AtomId) -> Option<AtomId> {
        let index = self.custom_prop_index.borrow();
        let mut head = id;
        loop {
            if let Some(&entry_id) = index.checkpoints.get(&(head, name)) {
                return self.custom_props.get(entry_id).value;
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
        while current.0 != 0 && trail.len() < MAX_CUSTOM_PROP_WALK {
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
        assert_eq!(initial.line_height_px(), None);
        assert_eq!(initial.flags, INITIAL_FLAGS);
        let rare = pool.rare_layout(RareLayoutId(0));
        assert_eq!(rare.tab_size, crate::computed::TabSize::Number(8.0));
        assert_eq!(rare.flex_shrink, 1.0);
        assert_eq!(rare.orphans, 2);
        assert_eq!(rare.list_style_type, ListStyleType::Disc);
        let paint = pool.paint(PaintStyleId(0));
        assert_eq!(paint.color, Rgba8::BLACK);
        assert_eq!(paint.background_color, Rgba8::TRANSPARENT);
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
            color: Rgba8::rgba(1, 2, 3, 255),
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
            background_color: Rgba8::WHITE,
            color: Rgba8::rgba(10, 20, 30, 255),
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
        assert_eq!(paint.background_color, Rgba8::TRANSPARENT);
        assert_eq!(paint.color, Rgba8::rgba(10, 20, 30, 255));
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
        pool.release_lookup_tables();
        assert_eq!(pool.cached_inherited_custom_props(CustomPropsId(3)), None);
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
            ("outline-color", "currentcolor"),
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
            color: Rgba8::rgba(255, 0, 0, 128),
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
            color: Rgba8::rgba(1, 2, 3, 255),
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
        assert_eq!(pool.paint(paint_id).color, Rgba8::rgba(1, 2, 3, 255));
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
