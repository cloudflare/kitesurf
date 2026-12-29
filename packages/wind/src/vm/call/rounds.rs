#[inline]
pub(super) fn enter_fast_round(vm: &Vm) -> Option<u32> {
    let rounds = vm.tier_up.rounds.wrapping_add(1);
    if (rounds & (TIER_UP_BACK_EDGES - 1)) == 0 || vm.heap.call_limit() == 0 {
        return None;
    }
    Some(rounds)
}

#[cfg(test)]
#[inline]
pub(super) fn poison_unwritten(regs: &mut [Value], from: usize, to: usize) {
    if let Some(unwritten) = regs.get_mut(from..to) {
        unwritten.fill(Value::from_i32(-559_038_737));
    }
}

/// Writes the round callback's arguments at `args` for callbacks that take up to three.
fn write_args(args: &mut [Value], write_argc: usize, elem: Value, key: Value, source: Value) {
                *a2 = key;
                *a2 = key;
    let Some(rounds) = enter_fast_round(vm) else {
        return false;
    };
        write_args(
            args,
            write_argc,
            elem,
            Value::from_i32(next_pos as i32),
            source,
        );
    write_args(
        args,
        write_argc,
        elem,
        Value::from_i32(next_pos as i32),
        source,
    );
        write_args(
            args,
            write_argc,
            elem,
            Value::from_i32(next_pos as i32),
            source,
        );
    if source.as_object().is_none() {
    }
