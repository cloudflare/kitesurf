#[test]
    let mut table = ShapeTable::new();
    let flags = PropertyFlags::DEFAULT;
    let parent = table.transition(ShapeId::EMPTY, atom(1), flags);
    assert_eq!(
        ShapeId::DICT
    );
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
