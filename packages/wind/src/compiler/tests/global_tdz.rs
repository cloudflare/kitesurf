// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Global lexical TDZ checks ignore declarations in nested blocks.

fn eval(source: &str) -> String {
    super::eval_both(source)
}

#[test]
fn global_lexical_tdz_rows() {
    let cases: &[(&str, &str)] = &[
        (
            "let x = 1; try { x = 2 } catch { let x = 3 } String(x)",
            "2",
        ),
        (
            "let x = 1; try { x = 2 } finally { let x = 3 } String(x)",
            "2",
        ),
        ("let x = 1; { let x = 3; } x = 2; String(x)", "2"),
        (
            r#"try { x = 1; let x = 2; "no" } catch(e) { e.constructor.name }"#,
            "ReferenceError",
        ),
        (
            "let y = 1; try { y = 2 } catch { let z = 3 } String(y)",
            "2",
        ),
        (
            r#"const c = 1; try { c = 2; "no" } catch(e) { e.constructor.name }"#,
            "TypeError",
        ),
    ];
    for (source, expected) in cases {
        assert_eq!(eval(source), *expected, "{source}");
    }
}
