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
pub mod scroll;
pub mod rules;
pub mod shapes;
pub mod svg;
pub mod syntax;
pub mod text;
pub mod timelines;
pub mod transforms;
pub mod value;
pub mod webkit;

#[cfg(test)]
mod tests;

pub use syntax::{parse, parse_part, ExtCtx, Syntax};
pub use value::{ExtValue, Sep};

use crate::computed::{ExtId, StylePool};
use crate::limits::StyleLimits;
use crate::properties::{PropertyId, PROPERTY_ID_COUNT};
use crate::values::calc::EvalContext;

/// One `Ext` longhand row: property id, initial computed text, and syntax.
#[derive(Clone, Copy)]
pub struct ExtRow {
    pub id: PropertyId,
    pub initial: &'static str,
    pub syntax: &'static Syntax,
    pub initial_syntax: &'static Syntax,
}

/// Shared primitive syntax nodes used across families.
pub(crate) static NONE: Syntax = Syntax::Keywords(&["none"]);
pub(crate) static AUTO: Syntax = Syntax::Keywords(&["auto"]);
pub(crate) static NORMAL: Syntax = Syntax::Keywords(&["normal"]);
pub(crate) static AUTO_NONE: Syntax = Syntax::Keywords(&["auto", "none"]);
pub(crate) static NONE_ALL: Syntax = Syntax::Keywords(&["none", "all"]);
pub(crate) static CENTER: Syntax = Syntax::Keywords(&["center"]);
pub(crate) static COLOR: Syntax = Syntax::Color;
pub(crate) static URL: Syntax = Syntax::Url;
pub(crate) static STR: Syntax = Syntax::Str;
pub(crate) static ANGLE: Syntax = Syntax::Angle;
pub(crate) static IMAGE: Syntax = Syntax::Image;
pub(crate) static IDENT_ANY: Syntax = Syntax::Ident { not: &[] };
pub(crate) static INTEGER_ANY: Syntax = Syntax::Integer {
    min: i32::MIN,
    max: i32::MAX,
};
pub(crate) static NUMBER_ANY: Syntax = Syntax::Number {
    min: f32::MIN,
    max: f32::MAX,
};
pub(crate) static NUMBER_UNBOUNDED: Syntax = Syntax::Number {
    min: f32::NEG_INFINITY,
    max: f32::INFINITY,
};
pub(crate) static NUMBER_NON_NEGATIVE: Syntax = Syntax::Number {
    min: 0.0,
    max: f32::MAX,
};
pub(crate) static PERCENT_ANY: Syntax = Syntax::Percent { min: f32::MIN };
pub(crate) static PERCENT_UNBOUNDED: Syntax = Syntax::Percent {
    min: f32::NEG_INFINITY,
};
pub(crate) static PERCENT_NON_NEGATIVE: Syntax = Syntax::Percent { min: 0.0 };
pub(crate) static LENGTH_ANY: Syntax = Syntax::Length {
    min: f32::NEG_INFINITY,
};
pub(crate) static LENGTH_NON_NEGATIVE: Syntax = Syntax::Length { min: 0.0 };
/// Length or percentage with no lower bound, shared by several families.
pub(crate) static LENGTH_PCT: Syntax = Syntax::LengthPct {
    min: f32::NEG_INFINITY,
};
pub(crate) static LENGTH_PCT_NON_NEGATIVE: Syntax = Syntax::LengthPct { min: 0.0 };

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
    scroll::ROWS,
    rules::ROWS,
    shapes::ROWS,
    svg::ROWS,
    text::ROWS,
    timelines::ROWS,
    transforms::ROWS,
    webkit::ROWS,
];

/// Row per property id: family index in the high byte, offset in the low byte.
const ROW_TABLE: [u16; PROPERTY_ID_COUNT] = build_row_table();

const ROW_NONE: u16 = u16::MAX;

const fn build_row_table() -> [u16; PROPERTY_ID_COUNT] {
    let mut table = [ROW_NONE; PROPERTY_ID_COUNT];
    let mut family_index = 0;
    while family_index < FAMILIES.len() {
        let family = FAMILIES[family_index];
        assert!(family.len() < 256, "family too large for u16 row index");
        let mut offset = 0;
        while offset < family.len() {
            let index = family[offset].id as usize;
            if index < PROPERTY_ID_COUNT {
                table[index] = ((family_index as u16) << 8) | offset as u16;
            }
            offset += 1;
        }
        family_index += 1;
    }
    assert!(FAMILIES.len() < 255, "too many families for u16 row index");
    table
}

/// Look up the row for an Ext property id in O(1); every valid id is in range.
pub fn row(id: PropertyId) -> Option<&'static ExtRow> {
    let packed = ROW_TABLE[id as usize];
    if packed == ROW_NONE {
        return None;
    }
    let family = FAMILIES.get((packed >> 8) as usize)?;
    family.get((packed & 0xFF) as usize)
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
        parent_ext: ExtId(0),
    };
    let value = match syntax::parse_bare(row.initial_syntax, row.initial, &ctx) {
        syntax::BareParse::Value(value) => value,
        syntax::BareParse::NoMatch => return None,
        syntax::BareParse::Bail => {
            let mut scratch = StylePool::new();
            parse(row.initial_syntax, row.initial, &mut scratch, &ctx)?
        }
    };
    pool.cache_ext_initial(id, value.clone());
    Some(value)
}

/// Computed text for a row's syntax applied to `input`, as family tests assert.
#[cfg(test)]
pub(super) fn render_text(row: &ExtRow, input: &str) -> Option<String> {
    render_text_mode(row, input, crate::computed::WritingMode::HorizontalTb)
}

/// Computed text for a row in one writing mode.
#[cfg(test)]
pub(super) fn render_text_mode(
    row: &ExtRow,
    input: &str,
    writing_mode: crate::computed::WritingMode,
) -> Option<String> {
    let eval = EvalContext::default();
    let limits = StyleLimits::default();
    let ctx = ExtCtx {
        eval: &eval,
        dark_mode: false,
        limits: &limits,
        writing_mode,
        parent_ext: ExtId(0),
    };
    let mut pool = StylePool::new();
    let value = parse(row.syntax, input, &mut pool, &ctx)?;
    let mut out = String::new();
    value.write(&pool, &mut out);
    Some(out)
}

/// The row of `rows` for the named property; a missing name is a test defect.
#[cfg(test)]
pub(super) fn named_row<'a>(rows: &'a [ExtRow], property: &str) -> &'a ExtRow {
    rows.iter()
        .find(|row| crate::properties::property_meta(row.id).name() == property)
        .unwrap_or_else(|| panic!("no row for {property}"))
}

/// Assert each `(property name, input, expected)` case's computed text.
#[cfg(test)]
pub(super) fn check_cases(rows: &[ExtRow], cases: &[(&str, &str, Option<&str>)]) {
    for &(property, input, expected) in cases {
        let got = render_text(named_row(rows, property), input);
        assert_eq!(got.as_deref(), expected, "{property}: {input}");
    }
}

/// Assert each `(property id, input, expected)` case's computed text.
#[cfg(test)]
pub(super) fn check_id_cases(rows: &[ExtRow], cases: &[(PropertyId, &str, Option<&str>)]) {
    for &(id, input, expected) in cases {
        let row = rows
            .iter()
            .find(|row| row.id == id)
            .unwrap_or_else(|| panic!("no row for {id:?}"));
        let got = render_text(row, input);
        assert_eq!(got.as_deref(), expected, "{id:?}: {input}");
    }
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
                    parent_ext: ExtId(0),
                };
                let mut pool = StylePool::new();
                let name = property_meta(entry.id).name();
                let Some(value) = parse(entry.initial_syntax, entry.initial, &mut pool, &ctx)
                else {
                    panic!("initial parse failed for {name}");
                };
                // `initial_value` parses in a scratch pool, so initials must hold no table ids.
                let (mut own, mut other) = (String::new(), String::new());
                value.write(&pool, &mut own);
                value.write(&StylePool::new(), &mut other);
                assert_eq!(own, other, "initial of {name} needs its own pool");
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
