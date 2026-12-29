    arena.set_max_string_units(32);
    while arena.len(text) < 32 {
#[test]
fn templates_past_the_inline_buffer_still_copy_short_text() {
    let mut arena = StringArena::new();
    let head = Value::from_string(arena.intern_latin1(b"<li class=\""));
    let name = Value::from_string(arena.intern_latin1(b"product-1"));
    let tail = Value::from_string(arena.intern_latin1(b"\">7</li>"));
    let parts = [head, name, Value::from_i32(7), tail];
    let id = arena.short_template(&parts).expect("template");
    assert_eq!(
        arena.to_rust_string_lossy(id),
        "<li class=\"product-17\">7</li>"
    );
    assert!(arena.is_ascii(id));
    let fill = arena.intern_latin1(&[b'x'; TEMPLATE_INLINE]);
    let wide = arena
        .short_template(&[Value::from_string(fill), Value::from_string(fill)])
        .expect("past the inline buffer");
    assert_eq!(arena.len(wide) as usize, TEMPLATE_INLINE * 2);
    let full = arena.intern_latin1(&[b'x'; SHORT_TEMPLATE]);
    assert_eq!(
        arena.short_template(&[Value::from_string(full), head]),
        None
    );
}

