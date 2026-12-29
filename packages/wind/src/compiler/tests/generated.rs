//! Random functions full of side effects, compiled eagerly and lazily by the AST compiler.
use crate::value::ChunkId;
use crate::{DefaultHost, Realm};

fn show(vm: &Vm, value: Value) -> String {
    if let Some(int) = value.as_i32() {
        return format!("i{int}");
    }
    if value.is_f64() {
        return format!("f{:016x}", value.as_f64_unchecked().to_bits());
    }
    if let Some(flag) = value.as_bool() {
        return format!("b{flag}");
    }
    if value.is_undefined() {
        return "undefined".to_string();
    }
    if value.is_null() {
        return "null".to_string();
    }
    if let Some(id) = value.as_string() {
        return format!("s{}", vm.heap.strings.to_rust_string_lossy(id));
    }
    "other".to_string()
}

fn execute(vm: &mut Vm, id: ChunkId) -> String {
    let this = vm
        .global_object
        .map_or(Value::UNDEFINED, Value::from_object);
    match vm.execute_chunk(id, this, &[], &mut DefaultHost) {
        Ok(value) => show(vm, value),
        Err(error) => format!("{:?}:{}", error.kind, error.message),
    }
}
