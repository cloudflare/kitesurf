// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Calc and calc-size interning store and fitting.
use std::cell::RefCell;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use rustc_hash::FxHashMap;
use smallvec::SmallVec;
use style::values::computed::length_percentage::CalcLengthPercentage;
use style::values::computed::Length;

use super::hash::hash_f32_bits;
use super::length::{
    clamp_used_length, layout_length, CalcSizeBasis, CalcSizeData, LengthPct, LengthPctAuto,
};
use crate::calc_tree::CalcTree;

#[derive(Debug)]
pub(super) struct InternedCalc {
    expr: InternedExpr,
    px: f32,
    pct: f32,
}

/// The stored calc expression: a Stylo value until Stylo is removed, or a Sand tree.
#[derive(Debug, PartialEq)]
pub(super) enum InternedExpr {
    Stylo(CalcLengthPercentage),
    Tree(CalcTree),
}

/// Entries live with one layout engine, so a document that fills this bound frees it on drop.
pub(super) const MAX_INTERNED_CALCS: usize = 1024;

/// Per-layout interned calc and calc-size tables, reclaimed when the owner drops.
#[derive(Debug, Default)]
pub(crate) struct CalcStore {
    pub(super) tables: Rc<RefCell<CalcTables>>,
}

#[derive(Debug, Default)]
pub(super) struct CalcTables {
    pub(super) calcs: Vec<InternedCalc>,
    /// Entry indices by fingerprint, so a lookup touches only equal-fingerprint entries.
    calc_slots: FxHashMap<u64, SmallVec<[u32; 2]>>,
    pub(super) sizes: Vec<CalcSizeData>,
    size_slots: FxHashMap<u64, SmallVec<[u32; 2]>>,
}

thread_local! {
    static ACTIVE_CALCS: RefCell<Option<Rc<RefCell<CalcTables>>>> = const { RefCell::new(None) };
}

pub(crate) struct CalcGuard {
    _owner: Rc<RefCell<CalcTables>>,
    prev: Option<Rc<RefCell<CalcTables>>>,
}

impl CalcStore {
    /// Activate this store for calc interning and resolution until the guard drops.
    pub(crate) fn enter(&self) -> CalcGuard {
        let current = Rc::clone(&self.tables);
        let prev = ACTIVE_CALCS.with(|slot| slot.replace(Some(current)));
        CalcGuard {
            _owner: Rc::clone(&self.tables),
            prev,
        }
    }
}

impl Drop for CalcGuard {
    fn drop(&mut self) {
        ACTIVE_CALCS.with(|slot| {
            *slot.borrow_mut() = self.prev.take();
        });
    }
}

fn with_calcs<R>(f: impl FnOnce(&mut CalcTables) -> R) -> Option<R> {
    let owner = ACTIVE_CALCS.with(|slot| slot.borrow().clone())?;
    let mut tables = owner.borrow_mut();
    Some(f(&mut tables))
}

fn read_calcs<R>(f: impl FnOnce(&CalcTables) -> R) -> Option<R> {
    let owner = ACTIVE_CALCS.with(|slot| slot.borrow().clone())?;
    let tables = owner.borrow();
    Some(f(&tables))
}

/// The bucket of an interned `calc()`: its `(px, pct)` line, which `sample_parts` derives from it.
fn calc_fingerprint(px: f32, pct: f32) -> u64 {
    (u64::from(hash_f32_bits(px)) << 32) | u64::from(hash_f32_bits(pct))
}

/// The bucket of interned `calc-size()` data, hashed with the equality rules of its floats.
fn size_fingerprint(data: &CalcSizeData) -> u64 {
    let mut hasher = rustc_hash::FxHasher::default();
    data.basis.hash(&mut hasher);
    hash_f32_bits(data.size_coeff).hash(&mut hasher);
    hash_f32_bits(data.px).hash(&mut hasher);
    hash_f32_bits(data.pct).hash(&mut hasher);
    hasher.finish()
}

pub(super) fn intern_calc_size(data: CalcSizeData) -> Option<u32> {
    with_calcs(|tables| {
        let key = size_fingerprint(&data);
        let bucket = tables.size_slots.entry(key).or_default();
        for &index in bucket.iter() {
            if tables.sizes.get(index as usize) == Some(&data) {
                return Some(index);
            }
        }
        tables.sizes.push(data);
        let index = (tables.sizes.len() - 1) as u32;
        bucket.push(index);
        Some(index)
    })
    .flatten()
}

pub(super) fn calc_size_data(index: u32) -> Option<CalcSizeData> {
    read_calcs(|tables| tables.sizes.get(index as usize).copied()).flatten()
}

pub(super) fn intern_calc(calc: &CalcLengthPercentage, px: f32, pct: f32) -> Option<u32> {
    intern_calc_expr(InternedExpr::Stylo(calc.clone()), px, pct)
}

fn intern_calc_tree(tree: &CalcTree, px: f32, pct: f32) -> Option<u32> {
    intern_calc_expr(InternedExpr::Tree(tree.clone()), px, pct)
}

/// The entry index of `expr`, adding it when the table has room.
fn intern_calc_expr(expr: InternedExpr, px: f32, pct: f32) -> Option<u32> {
    with_calcs(|tables| {
        let bucket = tables
            .calc_slots
            .entry(calc_fingerprint(px, pct))
            .or_default();
        for &index in bucket.iter() {
            let same = tables
                .calcs
                .get(index as usize)
                .is_some_and(|entry| entry.expr == expr);
            if same {
                return Some(index);
            }
        }
        if tables.calcs.len() >= MAX_INTERNED_CALCS {
            return None;
        }
        tables.calcs.push(InternedCalc { expr, px, pct });
        let index = (tables.calcs.len() - 1) as u32;
        bucket.push(index);
        Some(index)
    })
    .flatten()
}

pub(super) fn resolve_calc_expr(index: u32, basis: f32) -> f32 {
    read_calcs(|tables| {
        tables.calcs.get(index as usize).map_or(0.0, |entry| {
            let value = match &entry.expr {
                InternedExpr::Stylo(calc) => calc.resolve(Length::new(basis)).px(),
                InternedExpr::Tree(tree) => tree.resolve(basis),
            };
            clamp_used_length(value)
        })
    })
    .unwrap_or(0.0)
}

pub(super) fn calc_expr_parts(index: u32) -> (f32, f32) {
    read_calcs(|tables| {
        tables
            .calcs
            .get(index as usize)
            .map_or((0.0, 0.0), |entry| (entry.px, entry.pct))
    })
    .unwrap_or((0.0, 0.0))
}

fn calc_matches_line(sample: &impl Fn(f32) -> f32, px: f32, pct: f32, basis: f32) -> bool {
    let actual = sample(basis);
    let predicted = px + pct * basis;
    let tolerance = 1.0e-3 * actual.abs().max(predicted.abs()).max(1.0);
    (actual - predicted).abs() <= tolerance || (actual - predicted.max(0.0)).abs() <= tolerance
}

fn calc_fit_minmax(sample: &impl Fn(f32) -> f32) -> Option<(f32, f32, bool)> {
    let eps = 1.0e-3;
    let start = sample(0.0);
    let near = sample(eps);
    let a_pct = (near - start) / eps;
    let large = 1.0e6;
    let far = sample(large);
    let beyond = sample(large * 2.0);
    let b_pct = (beyond - far) / large;
    let b_px = far - b_pct * large;
    let (const_px, pct_px, pct) = if a_pct.abs() <= 1.0e-6 {
        (start, b_px, b_pct)
    } else if b_pct.abs() <= 1.0e-6 {
        (b_px, start, a_pct)
    } else {
        return None;
    };
    if pct_px.abs() > 1.0e-3 {
        return None;
    }
    Some((const_px, pct, a_pct > b_pct))
}

fn calc_fits_minmax(sample: &impl Fn(f32) -> f32, const_px: f32, pct: f32, min: bool) -> bool {
    [0.0, 0.5, 1.0, 10.0, 100.0, 1000.0, 1.0e6]
        .into_iter()
        .all(|basis| {
            let predicted = if min {
                const_px.min(pct * basis)
            } else {
                const_px.max(pct * basis)
            };
            let actual = sample(basis);
            let tolerance = 1.0e-3 * actual.abs().max(predicted.abs()).max(1.0);
            (actual - predicted).abs() <= tolerance
        })
}

/// Fit a Sand calc tree to a Wave length, interning it when it has no line form.
#[cold]
pub(crate) fn calc_tree_length_pct(tree: &CalcTree) -> LengthPct {
    if let Some((px, pct)) = tree.linear() {
        if pct == 0.0 {
            return LengthPct::Px(layout_length(px));
        }
        if px == 0.0 {
            return LengthPct::Percent(pct / 100.0);
        }
        return LengthPct::Calc {
            px,
            pct: pct / 100.0,
        };
    }
    let sample = |basis: f32| tree.resolve(basis);
    let parts = sample_parts(&|basis| clamp_used_length(sample(basis)));
    fit_length_pct(&sample, parts, || intern_calc_tree(tree, parts.0, parts.1))
}

/// Fit a resolved length-percentage sample to a Wave length without an interned fallback.
#[cold]
pub(crate) fn fitted_length_pct(sample: impl Fn(f32) -> f32) -> LengthPct {
    let parts = sample_parts(&sample);
    fit_length_pct(&sample, parts, || None)
}

#[cold]
pub(super) fn fit_length_pct(
    sample: &impl Fn(f32) -> f32,
    (px, pct): (f32, f32),
    intern: impl FnOnce() -> Option<u32>,
) -> LengthPct {
    if [0.0, 1.0, 100.0, 1000.0, 1.0e6]
        .into_iter()
        .any(|basis| !sample(basis).is_finite())
    {
        return intern().map_or(LengthPct::Calc { px, pct }, LengthPct::CalcExpr);
    }
    if [0.0, 1.0, 100.0, 1000.0, 1.0e6]
        .into_iter()
        .all(|basis| calc_matches_line(sample, px, pct, basis))
    {
        return LengthPct::Calc { px, pct };
    }
    if let Some((const_px, pct, min)) = calc_fit_minmax(sample) {
        if calc_fits_minmax(sample, const_px, pct, min) {
            return if min {
                LengthPct::MinConstPct { px: const_px, pct }
            } else {
                LengthPct::MaxConstPct { px: const_px, pct }
            };
        }
    }
    intern().map_or(LengthPct::Calc { px, pct }, LengthPct::CalcExpr)
}

#[cold]
pub(super) fn sample_parts(sample: &impl Fn(f32) -> f32) -> (f32, f32) {
    let start = sample(0.0);
    let unit = sample(1.0);
    if start != 0.0 && unit != 0.0 {
        let near = unit - start;
        // A large length hides digits of the percentage at 1px, but not at a wide basis. A sum
        // that must not be negative and gets smaller is a line only until it reaches zero.
        let mut basis = 4096.0;
        while basis > 1.0 && sample(basis) == 0.0 {
            basis *= 0.5;
        }
        let wide = (sample(basis) - start) / basis;
        let is_line = (wide - near).abs() <= 1.0e-5 * start.abs().max(1.0);
        return (start, if is_line { wide } else { near });
    }
    if start > 0.0 {
        let mut basis = 0.5;
        for _ in 0..32 {
            let value = sample(basis);
            if value > 0.0 {
                return (start, (value - start) / basis);
            }
            basis *= 0.5;
        }
    }
    const LARGE: f32 = 1.0e6;
    let first = sample(LARGE);
    let second = sample(LARGE * 2.0);
    let pct = (second - first) / LARGE;
    (first - pct * LARGE, pct)
}

/// Builds a `calc-size()` value from its basis and linear size sum.
pub(crate) fn calc_size_from_parts(
    basis: CalcSizeBasis,
    size_coeff: f32,
    px: f32,
    pct: f32,
) -> LengthPctAuto {
    let data = CalcSizeData {
        basis,
        size_coeff,
        px,
        pct,
    };
    // `calc-size(<keyword>, size)` is that keyword.
    if (data.size_coeff, data.px, data.pct) == (1.0, 0.0, 0.0) {
        let keyword = match basis {
            CalcSizeBasis::Auto => Some(LengthPctAuto::Auto),
            CalcSizeBasis::MinContent => Some(LengthPctAuto::MinContent),
            CalcSizeBasis::MaxContent => Some(LengthPctAuto::MaxContent),
            CalcSizeBasis::FitContent => Some(LengthPctAuto::FitContent),
            CalcSizeBasis::Stretch => Some(LengthPctAuto::Stretch),
            CalcSizeBasis::LengthPct(_) => None,
        };
        if let Some(keyword) = keyword {
            return keyword;
        }
    }
    intern_calc_size(data).map_or(LengthPctAuto::Auto, |index| LengthPctAuto::CalcSize {
        index,
    })
}
