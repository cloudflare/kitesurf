fn string_value(heap: &mut Heap, text: String) -> Value {
    Value::from_string(heap.alloc_string(text))
            Some(string_value(&mut vm.heap, name))
            Some(string_value(&mut vm.heap, found.unwrap_or_default()))
                Some(text) => string_value(&mut vm.heap, text),
        Some(value) => string_value(&mut vm.heap, value),
