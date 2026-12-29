    let escaped = ok(&escape(&u("abc-_.!~*()+ /@é€😀")).expect("escape"));
    assert_eq!(ok(&escape(&[0xD800]).expect("escape")), "%uD800");
        ok(&unescape(&u("%u0041%41%uD83D%uDE00%u00e9%u")).expect("unescape")),
    assert_eq!(
        ok(&unescape(&u("%U0041%u0041")).expect("unescape")),
        "%U0041A"
    );
    assert_eq!(ok(&unescape(&u("%u12")).expect("unescape")), "%u12");
    assert_eq!(
        unescape(&escape(&original).expect("escape")).expect("unescape"),
        original
    );

#[test]
fn escape_and_unescape_controls_for_latin1_surrogates_and_percent() {
    let script = r#"
        [escape("caf\u00e9%\uD800"), unescape("%E9%25%uD800").charCodeAt(2), unescape("%")].join("|")
    "#;
    assert_eq!(
        crate::eval_fresh(script).expect("eval"),
        "caf%E9%25%uD800|55296|%"
    );
}
