// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Line terminators in comments, checked through the single-pass and AST compilers.

use super::*;

#[test]
fn line_terminators_end_single_pass_comments() {
    for (source, expected) in [
        ("var x = 1; // c\u{2028}x = 2; x", "2"),
        ("var x = 1; // c\u{2029}x = 2; x", "2"),
        ("var a = 1/*\u{2028}*/var b = 2; a + b", "3"),
        ("var a = 1/*\u{2029}*/var b = 2; a + b", "3"),
        ("// caf\u{e9} \u{2026} text\n7", "7"),
    ] {
        assert_parity(source);
        assert_eq!(
            crate::eval_fresh(source).as_deref(),
            Ok(expected),
            "{source}"
        );
    }
}

#[test]
fn html_like_comments_follow_line_terminators() {
    for (source, expected) in [
        ("var x = 1; <!-- c\u{2028}x = 2; x", "2"),
        ("var x = 1; <!-- c\u{2029}x = 2; x", "2"),
        ("var x = 1;\n--> c\u{2028}x = 2; x", "2"),
        ("var x = 1;\n--> c\u{2029}x = 2; x", "2"),
        ("var y = 3; var x = y <!--y\n; x", "3"),
    ] {
        assert_bails(source);
        let show = format!("i{expected}");
        assert_eq!(run_ast(source).as_deref(), Ok(show.as_str()), "{source}");
        assert_eq!(
            crate::eval_fresh(source).as_deref(),
            Ok(expected),
            "{source}"
        );
    }
}
