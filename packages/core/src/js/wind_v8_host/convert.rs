    classes::wind_class_to_v8(vm, shared, id)
/// The V8 string for the name of a property, which can have lone surrogates.
pub(super) fn name_to_v8(name: &str) -> JsValue {
    if wind::names::has_stand_in(name) {
        return utf16_to_v8(&wind::names::to_units(name));
    }
    JsValue::from_str(name)
}

    Value::from_string(strings::intern_string(vm, text))
    if let Some(intrinsic) = wind_intrinsic_to_v8(vm, host, shared, id) {
        let out = if receiver_wind.to_bits() == value.to_bits() {
