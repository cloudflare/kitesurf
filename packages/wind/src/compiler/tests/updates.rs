
#[test]
fn a_left_symbol_is_rejected_before_the_right_operand_converts() {
    for op in ["-", "*", "/", "%", "**", "&", "|", "^", "<<", ">>", ">>>"] {
        for left in ["Symbol()", "({ valueOf() { return Symbol() } })"] {
            let source = format!(
                "(() => {{ let ran = 0; const r = {{ valueOf() {{ ran++; return 1 }} }}; \
                 try {{ {left} {op} r }} catch (e) {{ return e.name + ran }} }})()"
            );
            assert_eq!(eval(&source), "TypeError0", "{left} {op}");
        }
    }
    let plus = "(() => { let ran = 0; const r = { valueOf() { ran++; return 1 } }; \
        try { Symbol() + r } catch (e) { return e.name + ran } })()";
    assert_eq!(eval(plus), "TypeError1");
}
