    // Fall back to the builtin so its `RangeError` reaches the caller.
    match vm
        .try_with_text(id, |text| number_ops::parse_int(text, radix))
    {
        Ok(number) => Value::from_number(number),
        Err(_) => Value::EMPTY,
    }
