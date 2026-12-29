#[cold]
#[inline(never)]
fn overflow_error(vm: &mut Vm, pc: u32) -> OpResult {
    exception::raise_error(
        vm,
        pc,
        JsError::new(ErrorKind::RangeError, "Maximum BigInt size exceeded"),
    )
}

        match bigint_div::try_rem_fast(
        ) {
            Ok(value) => value,
            Err(_) => return overflow_error(vm, pc),
        }
        match bigint_div::try_div_fast(
        ) {
            Ok(value) => value,
            Err(_) => return overflow_error(vm, pc),
        }
            bigint_div::try_mul_mod_fast(
        match res {
            Ok(Some(big)) => return OpResult::Value(Value::from_bigint(vm.heap.alloc_bigint(big))),
            Ok(None) => {}
            Err(_) => return overflow_error(vm, pc),
        let width = crate::compiler::bytecode::decode::instruction_words(code[cursor]);
