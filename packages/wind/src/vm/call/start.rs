        (1, [_, this_cell, _, c0]) => (this_cell.raw(), c0.raw(), None),
        (2, [_, this_cell, _, c0, c1]) => (this_cell.raw(), c0.raw(), Some(c1.raw())),
    };
        Some(found) => found,
        None => {
        }
    };
    super::rounds::poison_unwritten(&mut vm.regs, from, to);
pub(super) fn pass(vm: &mut Vm, base: usize, this: Value, args: &[Value]) {
        && let Some(slots) = rest.get_mut(..args.len())
        slots.copy_from_slice(args);
