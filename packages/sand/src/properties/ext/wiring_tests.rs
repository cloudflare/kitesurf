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
            let Some(value) = parse(entry.initial_syntax, entry.initial, &mut pool, &ctx) else {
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
