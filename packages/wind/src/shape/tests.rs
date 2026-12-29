// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use core::num::NonZeroU32;
use alloc::vec;
use alloc::vec::Vec;

fn atom(raw: u32) -> Atom {
    Atom(raw)
}

#[test]
fn reserved_shape_ids_match_the_contract() {
    assert_eq!(ShapeId::EMPTY.0, 0);
    assert_eq!(ShapeId::DICT.0, 1);
    assert_eq!(ShapeId::HOST_OBJ.0, 2);
    assert_eq!(ShapeId::HOST_FN.0, 3);
    assert_eq!(ShapeId::PROXY.0, 4);
    assert_eq!(ShapeId::DENSE_ARRAY.0, 5);
    assert_eq!(ShapeId::FIRST_DYNAMIC, 6);
    assert!(ShapeId::EMPTY.is_reserved());
    assert!(!ShapeId(ShapeId::FIRST_DYNAMIC).is_reserved());
}

#[test]
fn pool_helpers_match_slab_classes() {
    assert_eq!(pool_for_prop_count(0), 0);
    assert_eq!(inline_slot_count(0), 0);
    assert_eq!(pool_for_prop_count(1), 1);
    assert_eq!(pool_for_prop_count(2), 1);
    assert_eq!(inline_slot_count(2), 2);
    assert_eq!(pool_for_prop_count(3), 2);
    assert_eq!(pool_for_prop_count(4), 2);
    assert_eq!(inline_slot_count(4), 4);
    assert_eq!(pool_for_prop_count(5), 3);
    assert_eq!(pool_for_prop_count(6), 3);
    assert_eq!(inline_slot_count(6), 6);
    assert_eq!(pool_for_prop_count(7), 4);
    assert_eq!(pool_for_prop_count(64), 4);
    assert_eq!(inline_slot_count(64), 8);
}

#[test]
fn transitions_share_and_lookup_properties() {
    let mut table = ShapeTable::new();
    let flags = PropertyFlags::DEFAULT;
    let first = table.transition(ShapeId::EMPTY, atom(1), flags);
    let second = table.transition(first, atom(2), flags);
    assert_eq!(second, table.transition(first, atom(2), flags));
    assert_ne!(first, second);
    assert_eq!(table.lookup(first, atom(1)).map(|s| s.offset), Some(0));
    assert_eq!(table.lookup(second, atom(1)).map(|s| s.offset), Some(0));
    assert_eq!(table.lookup(second, atom(2)).map(|s| s.offset), Some(1));
    assert_eq!(table.lookup(second, atom(3)), None);
    assert_eq!(table.lookup(ShapeId::EMPTY, atom(1)), None);
    assert_eq!(table.lookup(ShapeId::DICT, atom(1)), None);
}

#[test]
fn transition_table_branches_and_builds_lookup_map() {
    let mut table = ShapeTable::new();
    let flags = PropertyFlags::DEFAULT;
    let a = table.transition(ShapeId::EMPTY, atom(1), flags);
    let ab = table.transition(a, atom(2), flags);
    let ac = table.transition(a, atom(3), flags);
    assert_ne!(ab, ac);
    let mut current = ShapeId::EMPTY;
    for index in 0..=MAX_FAST_LOOKUP_PROPS {
        current = table.transition(current, atom(10 + u32::from(index)), flags);
    }
    for index in 0..=MAX_FAST_LOOKUP_PROPS {
        let slot = table.lookup(current, atom(10 + u32::from(index)));
        assert_eq!(slot.map(|s| s.offset), Some(index));
    }
    assert_eq!(
        table.shape(current).map(|shape| shape.prop_count()),
        Some(MAX_FAST_LOOKUP_PROPS + 1)
    );
}

fn chain(table: &mut ShapeTable, start: ShapeId, names: core::ops::Range<u32>) -> Vec<ShapeId> {
    let mut shapes = vec![start];
    for name in names {
        let parent = shapes[shapes.len() - 1];
        table.prepare_named(parent, atom(name));
        shapes.push(table.transition(parent, atom(name), PropertyFlags::DEFAULT));
    }
    shapes
}

#[test]
fn shapes_that_share_a_table_see_only_their_own_names() {
    let mut table = ShapeTable::new();
    let shapes = chain(&mut table, ShapeId::EMPTY, 0..100);
    for (count, &shape) in shapes.iter().enumerate() {
        for name in 0..100u32 {
            let own = (name < count as u32).then_some(name as u16);
            let found = table.lookup(shape, atom(name)).map(|slot| slot.offset);
            assert_eq!(found, own, "{name} in {count}");
        }
    }
    let mut branch = chain(&mut table, shapes[50], 70..90);
    branch.extend(chain(&mut table, shapes[100], 100..110));
    for name in 0..110u32 {
        let found = table.lookup(branch[20], atom(name)).map(|slot| slot.offset);
        let own = match name {
            0..50 => Some(name as u16),
            70..90 => Some(name as u16 - 20),
            _ => None,
        };
        assert_eq!(found, own, "{name} in the branch");
        let first = table
            .lookup(shapes[100], atom(name))
            .map(|slot| slot.offset);
        assert_eq!(
            first,
            (name < 100).then_some(name as u16),
            "{name} in the first"
        );
    }
}

#[test]
fn many_names_need_one_entry_each() {
    let mut table = ShapeTable::new();
    let shapes = chain(&mut table, ShapeId::EMPTY, 0..600);
    let last = usize::from(MAX_NAMED_SHAPE_PROPS);
    assert!(shapes[last].is_dynamic());
    assert_eq!(shapes[last + 1], ShapeId::DICT);
    let entries: usize = table.names.iter().map(HashMap::len).sum();
    assert_eq!(entries, last);
    let other = table.transition(shapes[80], atom(1000), PropertyFlags::DEFAULT);
    assert_eq!(other, ShapeId::DICT);
}

#[test]
fn symbol_computed_keys_keep_shapes_past_the_string_limit() {
    let mut table = ShapeTable::new();
    let flags = PropertyFlags::DEFAULT;
    let mut parent = ShapeId::EMPTY;
    for index in 0..20u32 {
        parent = table.transition(parent, atom(index), flags);
    }
    let symbol = Atom::from_symbol(SymbolId(100));
    assert!(table.expects_computed(parent, symbol));
    let with_symbol = table.transition_computed(parent, symbol);
    assert!(with_symbol.is_dynamic());
    let string = atom(100);
    assert!(!table.expects_computed(parent, string));
    assert_eq!(table.transition_computed(parent, string), ShapeId::DICT);
    for index in 0..MAX_COMPUTED_BRANCHES - 1 {
        let name = Atom::from_symbol(SymbolId(200 + u32::from(index)));
        assert!(table.transition_computed(parent, name).is_dynamic());
    }
    let last = Atom::from_symbol(SymbolId(200 + u32::from(MAX_COMPUTED_BRANCHES - 1)));
    assert_eq!(table.transition_computed(parent, last), ShapeId::DICT);
}

#[test]
fn local_symbol_shapes_are_bounded_by_max_shape_symbols() {
    let mut table = ShapeTable::new();
    let flags = PropertyFlags::DEFAULT;
    let parent = table.transition(ShapeId::EMPTY, atom(1), flags);
    for i in 0..MAX_SHAPE_SYMBOLS as u32 {
        let sym = Atom::from_symbol(SymbolId(100 + i));
        let next = table.transition(ShapeId::EMPTY, sym, flags);
        assert!(next.is_dynamic());
        assert!(table.names_symbol(SymbolId(100 + i)));
    }
    assert_eq!(table.symbol_count(), MAX_SHAPE_SYMBOLS);
    let extra_id = SymbolId(100 + MAX_SHAPE_SYMBOLS as u32);
    let extra = Atom::from_symbol(extra_id);
    let len_before = table.len();
    assert!(!table.expects_computed(parent, extra));
    assert!(!table.admit_computed(parent, extra));
    assert_eq!(table.transition(parent, extra, flags), ShapeId::DICT);
    assert_eq!(table.transition_named(parent, extra, flags), ShapeId::DICT);
    assert_eq!(
        table.transition_bounded(parent, extra, flags),
        ShapeId::DICT
    );
    assert_eq!(table.transition_computed(parent, extra), ShapeId::DICT);
    table.prepare_with(parent, extra, flags);
    assert_eq!(table.len(), len_before);
    assert!(!table.names_symbol(extra_id));
    let first_id = SymbolId(100);
    let first = Atom::from_symbol(first_id);
    assert!(table.expects_computed(parent, first));
    assert!(table.admit_computed(parent, first));
    let reused = table.transition_computed(parent, first);
    assert!(reused.is_dynamic());
    assert_eq!(table.transition(parent, first, flags), reused);
    assert_eq!(table.symbol_count(), MAX_SHAPE_SYMBOLS);
    assert!(
        table.held_bytes() >= table.symbols.capacity() * (core::mem::size_of::<SymbolId>() + 1)
    );
}

#[test]
fn transition_bounded_reuses_table_and_caps_extra_symbols() {
    let mut table = ShapeTable::new();
    let flags = PropertyFlags::DEFAULT;
    let mut created = Vec::new();
    for i in 1..=8u32 {
        let next = table.transition_bounded(ShapeId::EMPTY, atom(i), flags);
        assert!(next.is_dynamic());
        created.push(next);
    }
    let branches_after_table = table.computed_branches_in_use();
    let shapes_after_table = table.len();
    assert_eq!(branches_after_table, 8);
    for (idx, &expected) in created.iter().enumerate() {
        let reused = table.transition_bounded(ShapeId::EMPTY, atom(idx as u32 + 1), flags);
        assert_eq!(reused, expected);
    }
    assert_eq!(table.computed_branches_in_use(), branches_after_table);
    assert_eq!(table.len(), shapes_after_table);
    for reserved in [
        ShapeId::DICT,
        ShapeId::HOST_OBJ,
        ShapeId::HOST_FN,
        ShapeId::PROXY,
    ] {
        assert_eq!(
            table.transition_bounded(reserved, atom(99), flags),
            ShapeId::DICT
        );
    }
    assert_eq!(table.computed_branches_in_use(), branches_after_table);

    let parent = created[0];
    for i in 0..MAX_SHAPE_SYMBOLS as u32 {
        let sym = Atom::from_symbol(SymbolId(100 + i));
        assert!(table.transition(ShapeId::EMPTY, sym, flags).is_dynamic());
    }
    assert_eq!(table.symbol_count(), MAX_SHAPE_SYMBOLS);
    let branches_before_extra = table.computed_branches_in_use();
    let shapes_before_extra = table.len();
    let extra = Atom::from_symbol(SymbolId(100 + MAX_SHAPE_SYMBOLS as u32));
    assert_eq!(
        table.transition_bounded(parent, extra, flags),
        ShapeId::DICT
    );
    assert_eq!(table.computed_branches_in_use(), branches_before_extra);
    assert_eq!(table.len(), shapes_before_extra);

    let rooted = Atom::from_symbol(SymbolId(100));
    let first = table.transition_bounded(parent, rooted, flags);
    assert!(first.is_dynamic());
    assert_eq!(table.computed_branches_in_use(), branches_before_extra + 1);
    assert_eq!(table.transition_bounded(parent, rooted, flags), first);
    assert_eq!(table.computed_branches_in_use(), branches_before_extra + 1);
}

#[test]
fn property_limit_falls_back_to_dict_and_reserved_shapes_stay_sentinel() {
    let mut table = ShapeTable::new();
    let flags = PropertyFlags::DEFAULT;
    let mut current = ShapeId::EMPTY;
    for index in 0..MAX_SHAPE_PROPS {
        current = table.transition(current, atom(100 + u32::from(index)), flags);
    }
    assert!(current.is_dynamic());
    assert_eq!(table.transition(current, atom(200), flags), ShapeId::DICT);
    assert_eq!(
        table.transition(ShapeId::DICT, atom(1), flags),
        ShapeId::DICT
    );
    assert_eq!(
        table.transition(ShapeId::HOST_OBJ, atom(1), flags),
        ShapeId::DICT
    );
    assert_eq!(
        table.transition(ShapeId::HOST_FN, atom(1), flags),
        ShapeId::DICT
    );
    assert_eq!(
        table.transition(ShapeId::PROXY, atom(1), flags),
        ShapeId::DICT
    );
}

#[test]
fn deleting_last_property_returns_parent_and_middle_returns_dict() {
    let mut table = ShapeTable::new();
    let flags = PropertyFlags::DEFAULT;
    let a = table.transition(ShapeId::EMPTY, atom(1), flags);
    let ab = table.transition(a, atom(2), flags);
    assert_eq!(table.delete_property(ab, atom(2)), a);
    assert_eq!(table.delete_property(ab, atom(1)), ShapeId::DICT);
    assert_eq!(table.delete_property(a, atom(1)), ShapeId::EMPTY);
    assert_eq!(table.delete_property(ab, atom(9)), ab);
    assert_eq!(table.without(ab, atom(9), true), None);
    assert_eq!(table.without(ab, atom(2), false), Some(a));
    assert_eq!(table.without(ab, atom(1), false), None);
    let b = table.without(ab, atom(1), true).expect("a new shape");
    assert_eq!(table.without(ab, atom(1), false), Some(b));
    assert_eq!(table.lookup(b, atom(2)).map(|slot| slot.offset), Some(0));
    assert_eq!(table.lookup(b, atom(1)), None);
    assert_eq!(
        table.delete_property(ShapeId::EMPTY, atom(1)),
        ShapeId::DICT
    );
}

#[test]
fn proto_epochs_bump_per_bucket_and_globally() {
    let mut table = ShapeTable::new();
    assert_eq!(table.proto_epoch(0), 0);
    let object = ObjectId::new(NonZeroU32::new(21).expect("21 is nonzero"));
    let bumped = table.bump_proto_for_object(object);
    assert_eq!(bumped, 1);
    assert_eq!(table.proto_epoch_for(object), 1);
    assert_eq!(table.proto_epoch(((object.raw() + 1) % 16) as usize), 0);
    assert_eq!(table.global_proto_epoch(), 1);
    table.bump_all_proto_epochs();
    assert_eq!(table.proto_epoch(0), 1);
    assert_eq!(table.proto_epoch((object.raw() & 15) as usize), 2);
    assert_eq!(table.proto_epoch(15), 1);
    assert_eq!(table.global_proto_epoch(), 2);
    let before = table.global_proto_epoch();
    let ordinary = table.transition(ShapeId::EMPTY, atom(1), PropertyFlags::DEFAULT);
    assert!(ordinary.is_dynamic());
    assert_eq!(table.global_proto_epoch(), before);
    let accessor = table.transition(
        ordinary,
        atom(2),
        PropertyFlags::DEFAULT.union(PropertyFlags::ACCESSOR),
    );
    assert!(accessor.is_dynamic());
    assert_eq!(table.global_proto_epoch(), before + 1);
    let non_writable = table.transition(
        accessor,
        atom(3),
        PropertyFlags::ENUMERABLE | PropertyFlags::CONFIGURABLE,
    );
    assert!(non_writable.is_dynamic());
    assert_eq!(table.global_proto_epoch(), before + 2);
}

#[test]
fn flags_cover_attributes_and_prototype_ic_invalidation() {
    let combined = PropertyFlags::WRITABLE | PropertyFlags::ENUMERABLE;
    assert!(combined.contains(PropertyFlags::WRITABLE));
    assert!(!combined.contains(PropertyFlags::CONFIGURABLE));
    assert!(!combined.invalidates_prototype_ic());
    assert!(PropertyFlags::ACCESSOR.invalidates_prototype_ic());
    assert!(PropertyFlags::ENUMERABLE.invalidates_prototype_ic());
    assert!(PropertyFlags::DEFAULT.contains(PropertyFlags::CONFIGURABLE));
}

#[test]
fn changed_attributes_keep_every_name_in_its_slot() {
    let mut table = ShapeTable::new();
    for count in [1u32, 3, 9, 64] {
        let shapes = chain(&mut table, ShapeId::DENSE_ARRAY, 0..count);
        let shape = shapes[shapes.len() - 1];
        let frozen = table
            .with_attributes(shape, |_, _| PropertyFlags::ENUMERABLE)
            .expect("frozen");
        let again = table
            .with_attributes(shape, |_, _| PropertyFlags::ENUMERABLE)
            .expect("again");
        assert_eq!(frozen, again);
        assert_ne!(frozen, shape);
        assert_eq!(table.with_attributes(shape, |_, old| old), Some(shape));
        for name in 0..count {
            let slot = table.lookup(frozen, atom(name)).expect("name");
            assert_eq!(u32::from(slot.offset), name);
            assert_eq!(slot.flags, PropertyFlags::ENUMERABLE);
            let old = table.lookup(shape, atom(name)).expect("name");
            assert_eq!(old.flags, PropertyFlags::DEFAULT);
        }
    }
    let shapes = chain(&mut table, ShapeId::EMPTY, 0..100);
    let changed = table.with_attributes(shapes[100], |_, _| PropertyFlags::NONE);
    assert_eq!(changed, Some(ShapeId::DICT));
    let same = table.with_attributes(ShapeId::DICT, |_, old| old);
    assert_eq!(same, Some(ShapeId::DICT));
}

#[test]
fn repeated_computed_keys_promote_past_sixteen_while_unique_stay_dict() {
    let mut table = ShapeTable::new();
    let flags = PropertyFlags::DEFAULT;
    let mut base = ShapeId::EMPTY;
    for index in 0..u32::from(MAX_COMPUTED_SHAPE_PROPS) {
        base = table.transition(base, atom(index), flags);
    }
    assert_eq!(table.shape(base).map(Shape::prop_count), Some(16));
    for k in 100..105u32 {
        assert_eq!(table.transition_computed(base, atom(k)), ShapeId::DICT);
    }
    let k17 = atom(200);
    assert_eq!(table.transition_computed(base, k17), ShapeId::DICT);
    let s17 = table.transition_computed(base, k17);
    assert!(s17.is_dynamic());
    assert_eq!(table.transition_computed(base, k17), s17);
    assert_eq!(table.lookup(s17, k17).map(|slot| slot.offset), Some(16));
    for b in 1..MAX_REPEATED_COMPUTED_BRANCHES {
        let name = atom(300 + u32::from(b));
        assert_eq!(table.transition_computed(base, name), ShapeId::DICT);
        assert!(table.transition_computed(base, name).is_dynamic());
    }
    let overflow = atom(400);
    assert_eq!(table.transition_computed(base, overflow), ShapeId::DICT);
    assert_eq!(table.transition_computed(base, overflow), ShapeId::DICT);
    let mut full = ShapeId::EMPTY;
    for index in 0..u32::from(MAX_SHAPE_PROPS) {
        full = table.transition(full, atom(500 + index), flags);
    }
    let extra = atom(700);
    assert_eq!(table.transition_computed(full, extra), ShapeId::DICT);
    assert_eq!(table.transition_computed(full, extra), ShapeId::DICT);
    assert!(!table.admit_computed(full, extra));
    let cleared = atom(800);
    assert_eq!(table.transition_computed(s17, cleared), ShapeId::DICT);
    table.clear_pending_computed();
    assert_eq!(table.transition_computed(s17, cleared), ShapeId::DICT);
    assert!(table.transition_computed(s17, cleared).is_dynamic());
    let slow = atom(850);
    assert!(!table.admit_computed(s17, slow));
    assert!(table.admit_computed(s17, slow));
}

#[test]
fn hot_cold_soa_keeps_shape_behavior_and_clone_parity() {
    assert!(core::mem::size_of::<ShapeHot>() <= 20);
    let mut table = ShapeTable::new();
    let flags = PropertyFlags::DEFAULT;
    let mut chain = vec![ShapeId::EMPTY];
    for name in 1..=5u32 {
        let parent = chain[chain.len() - 1];
        chain.push(table.transition(parent, atom(name), flags));
    }
    let last = chain[chain.len() - 1];
    let branch = table.transition(chain[4], atom(9), flags);
    assert_eq!(table.hot.len(), table.cold.len());
    assert_eq!(table.lookup(last, atom(3)).map(|slot| slot.offset), Some(2));
    assert_eq!(table.transition(chain[4], atom(9), flags), branch);
    assert_eq!(table.delete_property(last, atom(5)), chain[4]);
    assert_eq!(table.delete_property(last, atom(3)), ShapeId::DICT);
    let mut cloned = table.clone();
    assert_eq!(cloned.hot.len(), cloned.cold.len());
    assert_eq!(cloned.len(), table.len());
    assert_eq!(
        cloned.computed_branches_in_use(),
        table.computed_branches_in_use()
    );
    for &id in &chain {
        assert_eq!(
            cloned.shape(id).map(Shape::prop_count),
            table.shape(id).map(Shape::prop_count)
        );
        assert_eq!(
            cloned.shape(id).map(Shape::parent),
            table.shape(id).map(Shape::parent)
        );
        assert_eq!(
            cloned.shape(id).map(Shape::last_atom),
            table.shape(id).map(Shape::last_atom)
        );
        for name in 1..=5u32 {
            assert_eq!(cloned.lookup(id, atom(name)), table.lookup(id, atom(name)));
        }
    }
    assert_eq!(cloned.transition(chain[4], atom(9), flags), branch);
    assert_eq!(cloned.delete_property(last, atom(5)), chain[4]);
}

#[test]
fn key_bloom_has_no_false_negatives_and_rejects_absent_atoms() {
    let mut table = ShapeTable::new();
    let shapes = chain(&mut table, ShapeId::EMPTY, 0..24);
    let updated = table
        .with_attributes(shapes[24], |_, _| PropertyFlags::ENUMERABLE)
        .expect("updated");
    let branch = chain(&mut table, shapes[12], 100..110);
    let deleted = table.without(shapes[8], atom(3), true).expect("deleted");
    assert_eq!(table.key_bloom.len(), table.hot.len());
    for (count, &shape) in shapes.iter().enumerate() {
        let bloom = table.key_bloom[shape.0 as usize];
        for name in 0..24u32 {
            let mask = atom_bloom_mask(atom(name));
            let found = table.lookup(shape, atom(name));
            if name < count as u32 {
                assert_eq!(bloom & mask, mask, "{name} in {count}");
                assert!(found.is_some(), "{name} in {count}");
            } else {
                assert!(found.is_none(), "{name} in {count}");
            }
        }
    }
    for &shape in &[updated, deleted, branch[branch.len() - 1]] {
        for name in 0..110u32 {
            let mask = atom_bloom_mask(atom(name));
            let expected = match shape {
                _ if shape == deleted => name < 8 && name != 3,
                _ if shape == updated => name < 24,
                _ => name < 12 || (100..110).contains(&name),
            };
            let found = table.lookup(shape, atom(name));
            assert_eq!(found.is_some(), expected, "{name}");
            if expected {
                let bloom = table.key_bloom[shape.0 as usize];
                assert_eq!(bloom & mask, mask, "{name}");
            }
        }
    }
    let absent = atom(24);
    let mask = atom_bloom_mask(absent);
    assert_ne!(table.key_bloom[shapes[24].0 as usize] & mask, mask);
    assert_eq!(table.lookup(shapes[24], absent), None);
}

#[test]
fn small_transitions_scan_up_to_six_then_promote_to_table() {
    assert!(core::mem::size_of::<ShapeCold>() <= 40);
    let mut table = ShapeTable::new();
    let flags = PropertyFlags::DEFAULT;
    let mut ids = Vec::new();
    for index in 0..7u32 {
        let id = table.transition(ShapeId::EMPTY, atom(100 + index), flags);
        ids.push(id);
        match &table.cold[ShapeId::EMPTY.0 as usize].transitions {
            Transitions::Single { .. } => assert_eq!(index, 0),
            Transitions::Small(entries) => {
                assert!((1..=5).contains(&index));
                assert_eq!(entries.len(), index as usize + 1);
            }
            Transitions::Table(table) => {
                assert_eq!(index, 6);
                assert_eq!(table.len(), 7);
            }
            Transitions::None => panic!("no transitions"),
        }
    }
    for (index, &id) in ids.iter().enumerate() {
        let name = atom(100 + index as u32);
        assert_eq!(table.transition(ShapeId::EMPTY, name, flags), id);
        assert_eq!(table.lookup(id, name).map(|slot| slot.offset), Some(0));
        assert_eq!(
            table.key_bloom[id.0 as usize] & atom_bloom_mask(name),
            atom_bloom_mask(name)
        );
    }
    assert_eq!(
        table.find_transition(ShapeId::EMPTY, atom(999), flags),
        None
    );
    let cloned = table.clone();
    assert_eq!(cloned.key_bloom, table.key_bloom);
}

#[test]
fn clean_add_protos_and_writable_data_shape_flag() {
    let mut table = ShapeTable::new();
    assert!(table.is_all_writable_data(ShapeId::EMPTY));
    let s1 = table.transition(ShapeId::EMPTY, atom(1), PropertyFlags::DEFAULT);
    let s2 = table.transition(s1, atom(2), PropertyFlags::WRITABLE);
    assert!(table.is_all_writable_data(s1));
    assert!(table.is_all_writable_data(s2));
    let acc = table.transition(
        s2,
        atom(3),
        PropertyFlags::DEFAULT.union(PropertyFlags::ACCESSOR),
    );
    let after_acc = table.transition(acc, atom(4), PropertyFlags::DEFAULT);
    assert!(!table.is_all_writable_data(acc));
    assert!(!table.is_all_writable_data(after_acc));
    let ro = table.transition(
        s2,
        atom(5),
        PropertyFlags::ENUMERABLE.union(PropertyFlags::CONFIGURABLE),
    );
    let after_ro = table.transition(ro, atom(6), PropertyFlags::DEFAULT);
    assert!(!table.is_all_writable_data(ro));
    assert!(!table.is_all_writable_data(after_ro));

    let p1 = ObjectId::from_raw(10).expect("nonzero");
    let p2 = ObjectId::from_raw(15).expect("nonzero");
    assert!(!table.is_clean_add_proto(p1.raw()));
    assert!(!table.is_known_add_proto(p1.raw()));
    assert!(table.is_clean_add_proto(0));
    table.insert_clean_add_proto(p1);
    table.insert_dirty_add_proto(p2);
    assert!(table.is_clean_add_proto(p1.raw()));
    assert!(table.is_known_add_proto(p1.raw()));
    assert!(!table.is_clean_add_proto(p2.raw()));
    assert!(table.is_known_add_proto(p2.raw()));
    for kind in 0..4 {
        table.insert_clean_add_proto(p1);
        table.insert_dirty_add_proto(p2);
        match kind {
            0 => {
                let _ = table.bump_proto_epoch(0);
            }
            1 => table.bump_all_proto_epochs(),
            2 => table.bump_gc_proto_epochs(),
            _ => table.reset_saturated_proto_epochs(),
        }
        assert!(!table.is_clean_add_proto(p1.raw()));
        assert!(!table.is_known_add_proto(p1.raw()));
        assert!(!table.is_clean_add_proto(p2.raw()));
        assert!(!table.is_known_add_proto(p2.raw()));
    }
}
