fn fill_unpacked<T>(
    vm: &mut Vm,
    dst: usize,
    count: usize,
    mut next: impl FnMut(&mut Vm, usize) -> Result<Option<T>, JsError>,
    mut map: impl FnMut(&mut Vm, T) -> Value,
) -> Result<bool, JsError> {
    let mut exhausted = false;
    for i in 0..count {
        let value = if exhausted {
            Value::UNDEFINED
        } else {
            match next(vm, i)? {
                Some(item) => map(vm, item),
                None => {
                    exhausted = true;
                    Value::UNDEFINED
                }
            }
        };
        vm.regs[dst + i] = value;
    }
    Ok(exhausted)
}

        fill_unpacked(
            vm,
            dst,
            count,
            |vm, _| {
                Ok::<_, JsError>(collections::keyed::next_entry::<(Value, Value)>(
                    vm,
                    payload,
                    &mut cursor,
                ))
            },
            |vm, (key, val)| pair_array(vm, key, val),
        )?;
            let value = crate::vm::iter::seq::read_dense_typed_elem(bytes, kind, i)
        fill_unpacked(
            vm,
            dst,
            count,
            |vm, i| typed_array_item(vm, source, i as i32),
            |_vm, value| value,
        )?;
        fill_unpacked(
            vm,
            dst,
            count,
            |vm, i| array_item(vm, host, source, i as i32),
            |_vm, value| value,
        )?;
        return unpack_collection_iterator(vm, source, id, header, dst, count, true);
        return unpack_collection_iterator(vm, source, id, header, dst, count, false);
fn unpack_collection_iterator(
    is_map: bool,
    let proto = if is_map {
        vm.intrinsics.map_iterator.proto
    } else {
        vm.intrinsics.set_iterator.proto
    let kind_range = if is_map {
        collections::weak::MAP_KEYS..=collections::weak::MAP_ENTRIES
    } else {
        collections::weak::SET_VALUES..=collections::weak::SET_ENTRIES
    };
    let intact = if is_map {
        map_iter_self_intact(vm)
    } else {
        set_iter_self_intact(vm)
        && header.proto == proto
        && kind_range.contains(&header.aux_u32)
        && intact
        let exhausted = if is_map {
            fill_unpacked(
                vm,
                dst,
                count,
                |vm, _| {
                    Ok::<_, JsError>(collections::keyed::next_entry::<(Value, Value)>(
                        vm,
                        payload,
                        &mut cursor,
                    ))
                },
                |vm, (key, val)| map_item(vm, kind, key, val),
            )?
        } else {
            fill_unpacked(
                vm,
                dst,
                count,
                |vm, _| {
                    Ok::<_, JsError>(collections::keyed::next_entry::<Value>(
                        vm,
                        payload,
                        &mut cursor,
                    ))
                },
                |vm, item| set_item(vm, kind, item),
            )?
        };
        fill_unpacked(
            vm,
            dst,
            count,
            |_vm, i| {
                let pos = index as usize + i;
                Ok::<_, JsError>((pos < len).then_some(pos))
            },
            |vm, pos| array_iter_item(vm, target_id, target_header.kind, kind, pos),
        )?;
    crate::vm::iter::seq::read_dense_typed_elem(bytes, (fast & 0xF) as u8, pos)
