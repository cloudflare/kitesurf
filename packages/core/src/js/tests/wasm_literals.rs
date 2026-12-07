// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::js::wasm_literals::wasm_module_literals;

const MAGIC: &[u8] = b"\0asm";

fn literals(source: &str) -> Vec<Vec<u8>> {
    wasm_module_literals(source, 8192, 16 * 1024 * 1024)
}

fn module(tail: &[u8]) -> Vec<u8> {
    [MAGIC, tail].concat()
}

#[test]
fn finds_module_literals_in_any_spelling() {
    let source = r#"
        module("\x00\x61\x73\x6d\x01\x00\x00\x00");
        module('\x00\x61\x73\x6D\x02');
        module("\0asm\u0003");
        module(`\u{0}asm\x04`);
        function f() { return [{ m: "\x00asm\x05" }]; }
    "#;
    assert_eq!(
        literals(source),
        [
            module(&[1, 0, 0, 0]),
            module(&[2]),
            module(&[3]),
            module(&[4]),
            module(&[5])
        ]
    );
}

#[test]
fn ignores_other_strings_comments_and_templates_with_substitutions() {
    let source = r#"
        // "\x00\x61\x73\x6d\x01"
        /* '\x00\x61\x73\x6d\x02' */
        const a = "\x00\x61\x73\x6e\x03";
        const b = `\x00\x61\x73\x6d${x}`;
        const c = "\x00\x61\x73";
        const d = "\x00\x61\x73\x6d\u0100";
    "#;
    assert_eq!(literals(source), Vec::<Vec<u8>>::new());
}

#[test]
fn dedupes_by_value() {
    let source = r#"m("\x00\x61\x73\x6d\x01"); m("\0asm\x01"); m("\x00\x61\x73\x6d\x01");"#;
    assert_eq!(literals(source), [module(&[1])]);
}

#[test]
fn a_script_that_does_not_parse_gives_none() {
    assert_eq!(
        literals(r#"m("\x00\x61\x73\x6d\x01"); function ("#),
        Vec::<Vec<u8>>::new()
    );
}

#[test]
fn stops_at_the_literal_cap_and_skips_what_the_byte_cap_cannot_take() {
    let source = r#"m("\0asm\x01"); m("\0asm\x02\x02\x02"); m("\0asm\x03"); m("\0asm\x04");"#;
    assert_eq!(
        wasm_module_literals(source, 2, usize::MAX),
        [module(&[1]), module(&[2, 2, 2])]
    );
    // 5 + 7 bytes exceed 11, so the second literal is skipped and the third still fits.
    assert_eq!(
        wasm_module_literals(source, 8, 11),
        [module(&[1]), module(&[3])]
    );
}
