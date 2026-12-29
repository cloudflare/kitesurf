    fn fast_set(&mut self, index: i32, value: Value) -> bool {
        assert!(fixture.fast_set(1, value), "{value:?}");
    assert!(fixture.fast_set(2, Value::from_f64(1.5)));
        assert!(!fixture.fast_set(0, value));
        assert!(!fixture.fast_set(2, value));
    assert!(!fast_set_elem(
        vm,
        Value::from_object(dv),
        Value::from_i32(0),
        Value::from_i32(42),
    ));
