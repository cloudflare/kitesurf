    let prefix_len = wind_buffer::buffer_committed_bytes(vm, id)?.len();
    let byte_len = info.len;
    if prefix_len > 0 {
            JsValue::from_f64(prefix_len as f64),
        let prefix = wind_buffer::buffer_committed_bytes(vm, id)?;
        if !copy_rust_to_view(intrinsics, prefix, &view) {
