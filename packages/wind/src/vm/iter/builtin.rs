use crate::compiler::bytecode::{ExtOp, decode_bx};
mod fast;

mod fast_tests;
#[cfg(test)]
pub(in crate::vm) use fast::{
    open_array_fast, open_async_iter_fast, skip_close_array_fast, step_array_iter,
    unpack_array_fast,
};

/// A `String` iterator at `position`, for closing a loop that a page gave a `return` method.
#[inline(never)]
fn string_iterator_at(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source: Value,
    position: i32,
) -> Result<Value, JsError> {
    let iterator = if collections::string_fast_path_ok(vm)
        && let Some(method) = super::gen_impl::hidden_global(vm, "__ks_string_iter_fn")
    {
        vm.call_value(method, source, &[], host)?
    } else {
        super::protocol::get_iterator(vm, host, source)?.0
    };
    let index = Atom::STRING_ITER_INDEX;
    crate::vm::set_property(vm, host, iterator, index, Value::from_i32(position), false)?;
    Ok(iterator)
}

    if let Some(id) = source.as_string() {
        if !string_is_intact(vm) {
            return false;
        }
        vm.heap.strings.flatten(id);
        write(vm, regs.iter, Value::from_i32(0));
        write(vm, regs.iter + 1, source);
        return true;
    }
        if let Some(id) = next.as_string() {
            let found = vm.heap.strings.next_code_point(id, position as u32);
            if let Some((_, end)) = found {
                write(vm, regs.iter, Value::from_i32(end as i32));
            }
            found.map(|(piece, _)| Value::from_string(piece))
        } else {
            write(vm, regs.iter, Value::from_i32(position.saturating_add(1)));
            array_item(vm, host, next, position)?
        }
        let source = read(vm, regs.iter + 1);
        let iterator = if source.as_string().is_some() {
            if string_is_intact(vm) {
                return Ok(true);
            }
            string_iterator_at(vm, host, source, position)?
        } else {
            if has_no_return(vm) {
                return Ok(true);
            }
            array::iterator_at(vm, host, source, position)?
        };
