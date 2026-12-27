// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Value engine for `Ext` longhands: typed computed values and static syntax.

pub mod anchors;
pub mod animations;
pub mod backgrounds;
pub mod basic;
pub mod containment;
pub mod fonts;
pub mod interface;
pub mod motion;
pub mod shapes;
pub mod svg;
pub mod syntax;
pub mod text;
pub mod transforms;
pub mod value;

#[cfg(test)]
mod tests;

pub use syntax::{parse, parse_part, ExtCtx, Syntax};
pub use value::{ExtValue, Sep};

use crate::computed::StylePool;
use crate::limits::StyleLimits;
use crate::properties::{PropertyId, PROPERTY_ID_COUNT};
use crate::values::calc::EvalContext;

/// One `Ext` longhand row: property id, initial computed text, and syntax.
#[derive(Clone, Copy)]
pub struct ExtRow {
    pub id: PropertyId,
    pub initial: &'static str,
    pub syntax: &'static Syntax,
}

/// Length or percentage with no lower bound, shared by several families.
pub(crate) static LENGTH_PCT: Syntax = Syntax::LengthPct {
    min: f32::NEG_INFINITY,
};

/// Space-separated list that collapses to its single item.
pub(crate) fn space_list(mut items: Vec<ExtValue>) -> ExtValue {
    if items.len() == 1 {
        return items.remove(0);
    }
    ExtValue::List {
        sep: Sep::Space,
        items: items.into_boxed_slice(),
    }
}

/// Every family's rows; family files append their own `ROWS`.
pub static FAMILIES: &[&[ExtRow]] = &[
    basic::ROWS,
    animations::ROWS,
    anchors::ROWS,
    backgrounds::ROWS,
    containment::ROWS,
    fonts::ROWS,
    interface::ROWS,
    motion::ROWS,
    shapes::ROWS,
    svg::ROWS,
    text::ROWS,
    transforms::ROWS,
];

/// Row per property id, built at compile time from every family.
const ROW_TABLE: [Option<&'static ExtRow>; PROPERTY_ID_COUNT] = build_row_table();

const fn build_row_table() -> [Option<&'static ExtRow>; PROPERTY_ID_COUNT] {
    let mut table = [None; PROPERTY_ID_COUNT];
    let mut family_index = 0;
    while family_index < FAMILIES.len() {
        let family = FAMILIES[family_index];
        let mut i = 0;
        while i < family.len() {
            let entry = &family[i];
            let index = entry.id as usize;
            if index < PROPERTY_ID_COUNT {
                table[index] = Some(entry);
            }
            i += 1;
        }
        family_index += 1;
    }
    table
}

/// Look up the row for an Ext property id in O(1); every valid id is in range.
pub fn row(id: PropertyId) -> Option<&'static ExtRow> {
    ROW_TABLE[id as usize]
}

/// Parse a row's initial text, cached once per pool. Simple keyword and
/// literal initials never allocate a scratch pool.
pub fn initial_value(pool: &StylePool, id: PropertyId) -> Option<ExtValue> {
    if let Some(value) = pool.ext_initial_cached(id) {
        return Some(value);
    }
    let row = row(id)?;
    let eval = EvalContext::default();
    let limits = StyleLimits::default();
    let ctx = ExtCtx {
        eval: &eval,
        dark_mode: false,
        limits: &limits,
        writing_mode: crate::computed::WritingMode::HorizontalTb,
    };
    let value = match syntax::parse_bare(row.syntax, row.initial, &ctx) {
        syntax::BareParse::Value(value) => value,
        syntax::BareParse::NoMatch => return None,
        syntax::BareParse::Bail => {
            let mut scratch = StylePool::new();
            parse(row.syntax, row.initial, &mut scratch, &ctx)?
        }
    };
    pool.cache_ext_initial(id, value.clone());
    Some(value)
}

#[cfg(test)]
mod wiring_tests {
    use super::*;
    use crate::properties::{property_meta, property_table};

    #[test]
    fn ext_rows_and_table_match() {
        let mut seen = std::collections::HashSet::new();
        for family in FAMILIES {
            for entry in *family {
                assert!(seen.insert(entry.id), "duplicate row {:?}", entry.id);
                assert_eq!(
                    property_meta(entry.id).grammar,
                    crate::properties::ValueGrammar::Ext
                );
                let eval = EvalContext::default();
                let limits = StyleLimits::default();
                let ctx = ExtCtx {
                    eval: &eval,
                    dark_mode: false,
                    limits: &limits,
                    writing_mode: crate::computed::WritingMode::HorizontalTb,
                };
                let mut pool = StylePool::new();
                assert!(
                    parse(entry.syntax, entry.initial, &mut pool, &ctx).is_some(),
                    "initial parse failed for {}",
                    property_meta(entry.id).name()
                );
            }
        }
        for meta in property_table() {
            if meta.grammar == crate::properties::ValueGrammar::Ext {
                assert!(
                    seen.contains(&meta.id),
                    "missing ExtRow for {}",
                    meta.name()
                );
            }
        }
    }
}
