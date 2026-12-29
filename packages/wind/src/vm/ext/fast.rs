//! Tier-2 fast paths of `Ext` instructions: one dense jump table of everything that finishes
//! inside the running frame without a root scope. `None` leaves the state untouched for the
//! family helpers in `vm::ext`.
    REST_MATERIALIZE, decode_bx,
const STEP_TWO: NonZeroI32 = NonZeroI32::new(2).unwrap();
/// Runs the extended instructions that finish without a root scope. Returns the distance to the
/// next instruction, `None` when a family helper has to take over with nothing changed yet.
pub(super) fn fast_step(
    instr_pc: u32,
) -> Option<i32> {
    match op {
        ExtOp::In => keyed::in_op_in_loop(vm, pin, word, payload).map(NonZeroI32::get),
        ExtOp::DeleteElem => delete_elem_in_loop(vm, pin, word, payload).map(NonZeroI32::get),
        ExtOp::IterStepPair => Some(iter::builtin::step_pair_fast(vm, pin, word, payload).get()),
        ExtOp::UnpackArray => {
            iter::builtin::unpack_array_fast(vm, pin, word, payload).map(NonZeroI32::get)
        ExtOp::IterOpen => {
            iter::builtin::open_array_fast(vm, pin, word, payload).map(NonZeroI32::get)
        }
        ExtOp::IterSkipClose => {
            iter::builtin::skip_close_array_fast(vm, pin, word, payload).map(NonZeroI32::get)
        }
        ExtOp::NewArray => Some(new_array_in_loop(vm, pin, word, payload).get()),
        ExtOp::CopyDataProps => copy_data_props_in_loop(vm, pin, word, payload).then_some(2),
        ExtOp::GetSuperProp => get_super_prop_in_loop(vm, pin, word, payload).map(NonZeroI32::get),
        ExtOp::SealTail => {
            vm.heap.strings.seal_tail();
            Some(2)
        }
        ExtOp::NewConstArray => {
            new_const_array_in_loop(vm, pin, base, word, payload).map(NonZeroI32::get)
        }
        ExtOp::AsyncIterOpen => {
            Some(iter::builtin::open_async_iter_fast(vm, base, word, payload).get())
        }
        ExtOp::NewClosure => {
            upvalue::new_closure_in_loop(vm, pin, base, word, payload).then_some(2)
        }
        ExtOp::CloseUpvals => {
            upvalue::close_scope_upvalues(vm, base as u32, decode_bx(word) as u8, payload);
            Some(2)
        }
        ExtOp::RestParams => rest_in_loop(vm, word, payload).then_some(2),
        ExtOp::BitNot => {
            let int = if value.is_i32() {
                value.as_i32_unchecked()
            } else if value.is_f64() {
                crate::builtins::number_ops::to_int32(value.as_f64_unchecked())
            } else {
                return None;
            };
        }
        ExtOp::ToAddPrim => {
            (!val.is_object() && !val.is_symbol()).then_some(2)
        }
        ExtOp::TemplateConcat => {
            iter::short_template(vm, base, payload as u8, (payload >> 8) as u8)
                .and_then(|value| put_reg(vm, base, decode_bx(word) as u8, value))
        }
        ExtOp::Throw => throw_in_loop(vm, pin, word, payload, instr_pc).map(NonZeroI32::get),
        ExtOp::DeleteProp => delete_prop_in_loop(vm, pin, word, payload).map(NonZeroI32::get),
        ExtOp::TypeOf => {
        }
        _ => None,
}

/// Writes a register and reports the two-word instruction length.
#[inline(always)]
fn put_reg(vm: &mut Vm, base: usize, dst: u8, value: Value) -> Option<i32> {
    if let Some(slot) = vm.regs.get_mut(base + usize::from(dst)) {
        *slot = value;
    Some(2)
}

/// Accessors, missing home/prototype, proxies, and exotic targets bail to `cold_step`.
    let value = crate::vm::ic::inherited(vm, start, atom);
    let result = if let Some((owner, elements)) =
        crate::vm::name_lists::find_const_array(vm, chunk, payload)
    {
        #[cfg(not(feature = "gc_zeal"))]
        {
            vm.heap
                .alloc_shared_class0(owner, elements, vm.intrinsics.array_proto)
        }
        #[cfg(feature = "gc_zeal")]
        {
            crate::builtins::shared::alloc_shared_array(vm, owner, elements)
        }
    } else {
        new_const_array_miss(vm, pin, chunk, payload)?
    };
    if !crate::vm::name_lists::mark_const_array_seen(vm, chunk, payload) {
    crate::vm::name_lists::insert_const_array(vm, chunk, payload, owner, elements);
    instr_pc: u32,
    if payload != 0 || vm.is_terminated() {
            let result = crate::vm::property::spread::alloc_spread_plain_fast(vm, class, source);
    crate::vm::property::spread::copy_plain_fast(vm, dest_id, src_id)
