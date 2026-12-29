use super::{R, err};
use crate::error::ErrorKind;
        dict.insert(Atom::LENGTH, PropertyFlags::NONE, length, Value::UNDEFINED);
pub(crate) fn store_characters(vm: &mut Vm, id: ObjectId) -> R<()> {
        return Ok(());
    let length = vm.heap.strings.len(text);
    vm.charge_work(u64::from(length))?;
    let mut entries = DictObject::try_with_capacity(length as usize + 1)
        .map_err(|_| err(ErrorKind::RangeError, "Invalid array length"))?;
        let name = vm.atoms.intern_u32(index);
    Ok(())
