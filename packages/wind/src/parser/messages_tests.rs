// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

/// Each row is a script and the message of the SyntaxError that V8 throws for it.
#[test]
fn syntax_errors_match_v8() {
    let rows: &[(&str, &str)] = &[
        ("var 1", "Unexpected number"),
        ("a b", "Unexpected identifier 'b'"),
        ("{", "Unexpected end of input"),
        ("\"abc", "Invalid or unexpected token"),
        (
            "await 1",
            "await is only valid in async functions and the top level bodies of modules",
        ),
        ("let a;let a", "Identifier 'a' has already been declared"),
        ("a=>{}()", "Unexpected token '('"),
        ("1=2", "Invalid left-hand side in assignment"),
        ("({a:1,b})=1", "Invalid left-hand side in assignment"),
        ("for(", "Unexpected end of input"),
        ("/a", "Invalid regular expression: missing /"),
        ("`a", "Unexpected end of input"),
        (
            "import x from 'y'",
            "Cannot use import statement outside a module",
        ),
        ("class{ }", "Unexpected token '{'"),
        (
            "function(){}",
            "Function statements require a function name",
        ),
        ("if", "Unexpected end of input"),
        ("var a = ;", "Unexpected token ';'"),
        (")", "Unexpected token ')'"),
        ("}", "Unexpected token '}'"),
        ("a..b", "Unexpected token '.'"),
        ("01n", "Invalid or unexpected token"),
        ("let let=1", "let is disallowed as a lexically bound name"),
        ("return 1", "Illegal return statement"),
        ("break", "Illegal break statement"),
        (
            "continue",
            "Illegal continue statement: no surrounding iteration statement",
        ),
        ("x:x:1", "Label 'x' has already been declared"),
        ("var a;let a", "Identifier 'a' has already been declared"),
        ("const c", "Missing initializer in const declaration"),
        ("new.target", "new.target expression is not allowed here"),
        ("super()", "'super' keyword unexpected here"),
        ("super.x", "'super' keyword unexpected here"),
        ("yield 1", "Unexpected number"),
        (
            "'use strict';yield=1",
            "Unexpected strict mode reserved word",
        ),
        (
            "'use strict';with(a){}",
            "Strict mode code may not include a with statement",
        ),
        (
            "'use strict';010",
            "Octal literals are not allowed in strict mode.",
        ),
        (
            "'use strict';delete x",
            "Delete of an unqualified identifier in strict mode.",
        ),
        (
            "'use strict';eval=1",
            "Unexpected eval or arguments in strict mode",
        ),
        (
            "'use strict';arguments=1",
            "Unexpected eval or arguments in strict mode",
        ),
        (
            "function f(a,a){'use strict'}",
            "Duplicate parameter name not allowed in this context",
        ),
        (
            "(a,a)=>1",
            "Duplicate parameter name not allowed in this context",
        ),
        (
            "({a(b,b){}})",
            "Duplicate parameter name not allowed in this context",
        ),
        (
            "'use strict';var public",
            "Unexpected strict mode reserved word",
        ),
        ("a?b", "Unexpected end of input"),
        (
            "({get a(b){}})",
            "Getter must not have any formal parameters.",
        ),
        (
            "({set a(){}})",
            "Setter must have exactly one formal parameter.",
        ),
        (
            "class A{constructor(){}constructor(){}}",
            "A class may only have one constructor",
        ),
        (
            "class A extends B{constructor(){super()}};class C{constructor(){super()}}",
            "'super' keyword unexpected here",
        ),
        (
            "label:function*g(){}",
            "Generators can only be declared at the top level or inside a block.",
        ),
        ("if(1)class C{}", "Unexpected token 'class'"),
        (
            "if(1)let a",
            "Lexical declaration cannot appear in a single-statement context",
        ),
        (
            "for(let x=1 of z);",
            "for-of loop variable declaration may not have an initializer.",
        ),
        (
            "for(const x;;);",
            "Missing initializer in const declaration",
        ),
        ("/[/", "Invalid regular expression: missing /"),
        ("/a/gg", "Invalid regular expression flags"),
        ("/a/x", "Invalid regular expression flags"),
        ("'\\u{110000}'", "Undefined Unicode code-point"),
        ("'\\x1'", "Invalid hexadecimal escape sequence"),
        (
            "a.#b",
            "Private field '#b' must be declared in an enclosing class",
        ),
        (
            "class A{#a;#a}",
            "Identifier '#a' has already been declared",
        ),
        (
            "class A{m(){this.#z}}",
            "Private field '#z' must be declared in an enclosing class",
        ),
        ("export default 1", "Unexpected token 'export'"),
        ("import.meta", "Cannot use 'import.meta' outside a module"),
        ("import(", "Unexpected end of input"),
        ("function f(", "Unexpected end of input"),
        ("f(1", "missing ) after argument list"),
        ("[1", "Unexpected end of input"),
        ("({a:1", "Unexpected end of input"),
        ("a+", "Unexpected end of input"),
        ("a=", "Unexpected end of input"),
        ("!", "Unexpected end of input"),
        ("1..", "Unexpected end of input"),
        ("0x", "Invalid or unexpected token"),
        ("0b2", "Invalid or unexpected token"),
        ("try{}", "Missing catch or finally after try"),
        ("try{}catch", "Unexpected end of input"),
        ("switch(1){case", "Unexpected end of input"),
        (
            "switch(1){default:default:}",
            "More than one default clause in switch statement",
        ),
        ("throw\n1", "Illegal newline after throw"),
        ("do x while(1) y", "Unexpected token 'while'"),
        (
            "-1**2",
            "Unary operator used immediately before exponentiation expression. Parenthesis must be used to disambiguate operator precedence",
        ),
        (
            "async function f(){function g(){await 1}}",
            "await is only valid in async functions and the top level bodies of modules",
        ),
        ("function*g(){function h(){yield 1}}", "Unexpected number"),
        ("let [a,a]=1", "Identifier 'a' has already been declared"),
        ("let a=1,a=2", "Identifier 'a' has already been declared"),
        ("({a=1})", "Invalid shorthand property initializer"),
        (
            "({__proto__:1,__proto__:2})",
            "Duplicate __proto__ fields are not allowed in object literals",
        ),
        ("a\n++", "Unexpected end of input"),
        (
            "for(var i=0 of x);",
            "for-of loop variable declaration may not have an initializer.",
        ),
        ("enum", "Unexpected reserved word"),
        ("var enum", "Unexpected reserved word"),
        ("class", "Unexpected end of input"),
        ("class A{", "Unexpected end of input"),
        (
            "class A{get constructor(){}}",
            "Class constructor may not be an accessor",
        ),
        (
            "class A{static prototype(){}}",
            "Classes may not have a static property named 'prototype'",
        ),
        ("\\u0061b c", "Unexpected identifier 'c'"),
        ("@a", "Invalid or unexpected token"),
        ("\u{2026}", "Invalid or unexpected token"),
        ("x=>{", "Unexpected end of input"),
        ("(a,b", "Unexpected end of input"),
        ("(a,)", "Unexpected token ')'"),
        ("()", "Unexpected token ')'"),
        ("(...a)", "Unexpected token '...'"),
        ("...a", "Unexpected token '...'"),
        ("[...a,]=1", "Rest element must be last element"),
        ("new a?.b()", "Invalid optional chain from new expression"),
        ("a?.b=1", "Invalid left-hand side in assignment"),
        ("let\nlet", "let is disallowed as a lexically bound name"),
    ];
    for (source, expected) in rows {
        let error = crate::eval_fresh(source).expect_err(source);
        assert_eq!(error.message, *expected, "{source}");
    }
}
