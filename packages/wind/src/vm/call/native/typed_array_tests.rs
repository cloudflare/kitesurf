#[test]
fn typed_array_set_preserves_overlap() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "var src = new Uint8Array(1048576); src[0] = 5; src[1048575] = 6; \
             var dst = new Uint8Array(1048576);",
        )
        .expect("setup");
    assert_eq!(
        engine
            .eval_script("dst.set(src); dst[0] + ',' + dst[1048575] + ',' + src[1048575]")
            .expect("copy"),
        "5,6,6"
    );
    assert_eq!(
        engine
            .eval_script(
                "var t = new Uint8Array([1, 2, 3, 4, 5, 6, 7, 8]); \
                 t.set(t.subarray(0, 4), 2); t.join(',')"
            )
            .expect("overlap"),
        "1,2,1,2,3,4,7,8"
    );
}

