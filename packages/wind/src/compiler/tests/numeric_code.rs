#[test]
fn leading_dot_decimals_that_the_fast_scanner_cannot_take_use_the_reader() {
    let cases = [
        (".12345678912345678", "0.12345678912345678"),
        (".12345678912345678e2", "12.345678912345678"),
        (".1_25", "0.125"),
        ("(.5).toString()", "0.5"),
    ];
    for (expression, expected) in cases {
        let script = format!("String({expression})");
        assert_eq!(eval_both(&script), expected, "{script}");
    }
    assert_eq!(
        eval_both("new Function('return .12345678912345678')()"),
        "0.12345678912345678"
    );
    assert_eq!(eval_both("eval('.1_25')"), "0.125");
}

