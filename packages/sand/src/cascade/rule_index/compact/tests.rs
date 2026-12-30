use super::*;
use crate::cascade::rule_index::{CustomNames, Origin};
use crate::dom::DefaultMediaEnv;
use crate::limits::StyleLimits;

fn add_sheet(index: &mut RuleIndex, css: &str) -> u16 {
    index
        .append_sheet(
            css,
            Origin::Author,
            None,
            &DefaultMediaEnv::default(),
            &StyleLimits::default(),
        )
        .expect("sheet slot")
}

fn rule_signatures(index: &RuleIndex) -> Vec<String> {
    let names = CustomNames {
        eager: &index.custom_names,
        lazy: &[],
        eager_arena: &index.decl_arena,
        lazy_arena: "",
    };
    index
        .rule_meta
        .iter()
        .enumerate()
        .map(|(rule, meta)| {
            let start = meta.decl_start as usize;
            let end = start + meta.decl_len as usize;
            let decls: Vec<String> = index
                .decls
                .get(start..end)
                .unwrap_or(&[])
                .iter()
                .map(|decl| {
                    let value = decl.value.get(&index.decl_arena).unwrap_or("");
                    let name = if decl.property == PropertyId::Custom {
                        names.get(decl.custom_id).unwrap_or("")
                    } else {
                        ""
                    };
                    format!("{:?}:{value}:{name}:{}", decl.property, decl.important)
                })
                .collect();
            let raw = meta
                .raw_decl()
                .map(|raw| index.lazy_decl_arena[raw.1 as usize..raw.2 as usize].to_owned())
                .unwrap_or_default();
            let scope = meta
                .scope_id()
                .and_then(|id| index.scopes.get(id as usize))
                .map(|scope| format!("{:?}", scope.root))
                .unwrap_or_default();
            let container = meta
                .container_query_id()
                .and_then(|id| index.container_queries.get(id as usize))
                .map(|query| format!("{:?}", query.condition))
                .unwrap_or_default();
            format!(
                "{:?}|{decls:?}|{raw}|{scope}|{container}|{}",
                index.rules[rule].selector,
                index.layer_rank(meta.layer)
            )
        })
        .collect()
}

#[test]
fn removed_sheet_frees_all_its_storage() {
    let mut index = RuleIndex::default();
    add_sheet(&mut index, ".base { color: red; --base: 1 }");
    index.publish();
    let css = ".tmp { color: var(--x); --x: blue } \
                   .n { width: 1px } \
                   @scope (.tmp) { .s { color: red } } \
                   @container (width > 1px) { .c { color: blue } } \
                   @layer { .l { color: green } }";
    let mut first = None;
    for round in 0..200 {
        let slot = add_sheet(&mut index, css);
        index.publish();
        assert!(index.remove_sheet(slot));
        index.publish();
        let sizes = (
            index.decls.len(),
            index.decl_arena.len(),
            index.lazy_decl_arena.len(),
            index.custom_names.len(),
            index.scopes.len(),
            index.container_queries.len(),
            index.layers.len(),
            index.sheets.len(),
        );
        if round == 0 {
            first = Some(sizes);
        } else {
            assert_eq!(Some(sizes), first);
        }
    }
}

#[test]
fn sheet_slots_are_reused_after_publish() {
    let mut index = RuleIndex::default();
    for round in 0..70_000 {
        let slot = index
            .append_sheet(
                "",
                Origin::Author,
                None,
                &DefaultMediaEnv::default(),
                &StyleLimits::default(),
            )
            .expect("slot available");
        assert!(index.remove_sheet(slot));
        if round % 1000 == 999 {
            index.publish();
        }
    }
}

#[test]
fn compacting_keeps_offsets_of_surviving_sheets() {
    let a =
        "@layer a { @scope (.a) { @container (width > 1px) { .a { --a: 1; color: var(--a) } } } }";
    let b =
        "@layer b { @scope (.b) { @container (width > 2px) { .b { --b: 2; color: var(--b) } } } }";
    let c =
        "@layer c { @scope (.c) { @container (width > 3px) { .c { --c: 3; color: var(--c) } } } }";
    let mut index = RuleIndex::default();
    add_sheet(&mut index, a);
    let slot_b = add_sheet(&mut index, b);
    add_sheet(&mut index, c);
    index.publish();
    assert!(index.remove_sheet(slot_b));
    index.publish();
    let mut reference = RuleIndex::default();
    add_sheet(&mut reference, a);
    add_sheet(&mut reference, c);
    reference.publish();
    assert_eq!(rule_signatures(&index), rule_signatures(&reference));
}

#[test]
fn appended_rules_survive_compaction_in_order() {
    let a1 = ".a1 { color: red }";
    let a2 = ".a2 { color: blue }";
    let c = ".c { color: green }";
    let mut index = RuleIndex::default();
    let slot_a = add_sheet(&mut index, a1);
    let slot_c = add_sheet(&mut index, c);
    assert!(index.append_rules(
        slot_a,
        a2,
        &DefaultMediaEnv::default(),
        &StyleLimits::default(),
    ));
    assert!(index.remove_sheet(slot_c));
    index.publish();
    let mut reference = RuleIndex::default();
    add_sheet(&mut reference, &format!("{a1} {a2}"));
    reference.publish();
    assert_eq!(rule_signatures(&index), rule_signatures(&reference));
}
#[test]
fn compaction_keeps_ancestor_masks_of_surviving_rules() {
    let mut index = RuleIndex::default();
    let slots =
        [".a .x{top:0}", ".b .y{top:0}", ".c .z{top:0}"].map(|css| add_sheet(&mut index, css));
    assert!(index.remove_sheet(slots[1]));
    index.publish();
    for (i, filter) in index.rule_filters.iter().enumerate() {
        let expected = crate::selectors::ancestor_mask(&index.rules[i].selector.ops);
        assert_eq!(filter.ancestor_mask(&index.ancestor_masks), expected);
    }
}

#[test]
fn compaction_shifts_only_real_declaration_offsets() {
    let mut index = RuleIndex::default();
    let gone = add_sheet(&mut index, ".gone{color:red;--gone:1}");
    add_sheet(&mut index, ".keep{color:blue;--keep:2}");
    index.publish();
    assert!(index.remove_sheet(gone));
    index.publish();
    let meta = &index.rule_meta[index.rules_for_class("keep")[0] as usize];
    let decls = &index.decls[meta.decl_start as usize..][..meta.decl_len as usize];
    let color = decls
        .iter()
        .find(|decl| decl.property == PropertyId::Color)
        .expect("color");
    assert_eq!(color.value, TextSpan::default());
    let custom = decls
        .iter()
        .find(|decl| decl.property == PropertyId::Custom)
        .expect("custom");
    assert_eq!(custom.value.get(&index.decl_arena), Some("2"));
    let names = CustomNames {
        eager: &index.custom_names,
        lazy: &[],
        eager_arena: &index.decl_arena,
        lazy_arena: "",
    };
    assert_eq!(names.get(custom.custom_id), Some("--keep"));
}
