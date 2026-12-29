        let body = vm.chunk_body(chunk)?;
            cooked.push(*body.consts.get(first + 1 + 2 * i).ok_or_else(|| {
                JsError::new(ErrorKind::InternalError, "template const out of range")
            })?);
            raw.push(*body.consts.get(first + 2 + 2 * i).ok_or_else(|| {
                JsError::new(ErrorKind::InternalError, "template const out of range")
            })?);
pub(crate) fn set_proto(vm: &mut Vm, target: Value, proto: Value) -> Result<bool, JsError> {
