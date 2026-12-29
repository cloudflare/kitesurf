use std::thread::LocalKey;
use wind::builtins::promise::Job;
use wind::vm::Vm;
use super::convert::{
};
    fn property_value(
        &self,
        vm: &mut Vm,
        slot: u32,
        receiver: &JsValue,
        key: &str,
        value: &JsValue,
    ) -> Value {
        }
    }


    fn apply(
        &self,
        vm: &mut Vm,
        function: &Function,
        this: &JsValue,
        args: &[Value],
    ) -> Result<Value, JsError> {
        let result = {
        };
        crate::js::wind_dom_fastpath::arm_v8_ran();
        match result {
            Ok(value) => Ok(v8_to_wind(vm, &self.shared, &value)),
            Err(error) => Err(v8_error_to_wind(vm, &self.shared, &error)),
        }
    }
// Descriptor names are fixed and recur on every host read. Only these six strings
// stay in V8; page-supplied keys must not accumulate handles for the realm's lifetime.
thread_local! {
    static FIELD_GET: JsValue = JsValue::from_str("get");
    static FIELD_SET: JsValue = JsValue::from_str("set");
    static FIELD_VALUE: JsValue = JsValue::from_str("value");
    static FIELD_WRITABLE: JsValue = JsValue::from_str("writable");
    static FIELD_ENUMERABLE: JsValue = JsValue::from_str("enumerable");
    static FIELD_CONFIGURABLE: JsValue = JsValue::from_str("configurable");
}

fn field_bool(desc: &JsValue, name: &'static LocalKey<JsValue>) -> Option<bool> {
fn field_js(desc: &JsValue, name: &'static LocalKey<JsValue>) -> Option<JsValue> {
        let receiver = recv_js.as_ref().unwrap_or(&target);
        let value = self.property_value(vm, slot, receiver, &key, &value_js);
            if let Some(id) = value.as_object() {
                }
            }
        }
        let receiver = recv_js.as_ref().unwrap_or(&target);
        let name = key_js.as_string().unwrap_or_default();
        Ok(self.property_value(vm, slot, receiver, &name, &value_js))
        // A bare call stays without a receiver: browsers reject it for methods of an object,
        // and guessing the object would let `location.assign` navigate after it was taken off.
        let default_receiver = if this.is_object() && this.as_object() == vm.global_object {
            let state = self.shared.borrow();
            state.lookup(state.global_handle)
        self.apply(vm, &function, &this_js, args)
    }

    fn call_builtin(
        &mut self,
        vm: &mut Vm,
        class: &str,
        key: &str,
        this: Value,
        args: &[Value],
    ) -> Option<Result<Value, JsError>> {
        let method: Function = method.dyn_into().ok()?;
        let this_js = wind_to_v8(vm, &self.shared, this);
        Some(self.apply(vm, &method, &this_js, args))
            writable: field_bool(&desc, &FIELD_WRITABLE),
            enumerable: field_bool(&desc, &FIELD_ENUMERABLE),
            configurable: field_bool(&desc, &FIELD_CONFIGURABLE),
        set_descriptor_field(vm, &self.shared, &descriptor, &FIELD_VALUE, desc.value);
        set_descriptor_field(vm, &self.shared, &descriptor, &FIELD_GET, desc.get);
        set_descriptor_field(vm, &self.shared, &descriptor, &FIELD_SET, desc.set);
        set_bool_field(&descriptor, &FIELD_WRITABLE, desc.writable);
        set_bool_field(&descriptor, &FIELD_ENUMERABLE, desc.enumerable);
        set_bool_field(&descriptor, &FIELD_CONFIGURABLE, desc.configurable);
        self.shared.borrow_mut().release_v8_handle(slot);
    fn queue_microtask(&mut self, vm: &mut Vm, job: Job) -> bool {
    name: &'static LocalKey<JsValue>,
fn set_bool_field(object: &Object, name: &'static LocalKey<JsValue>, value: Option<bool>) {
