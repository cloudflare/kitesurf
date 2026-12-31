// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;

/// Each row is a text and the message of the error that `JSON.parse` throws for it in V8.
#[test]
fn parse_errors_match_v8() {
    let rows: &[(&str, &str)] = &[
        ("", "Unexpected end of JSON input"),
        (
            "{",
            "Expected property name or '}' in JSON at position 1 (line 1 column 2)",
        ),
        ("}", "Unexpected token '}', \"}\" is not valid JSON"),
        ("[", "Unexpected end of JSON input"),
        ("]", "Unexpected token ']', \"]\" is not valid JSON"),
        (
            "{a:1}",
            "Expected property name or '}' in JSON at position 1 (line 1 column 2)",
        ),
        (
            "{'a':1}",
            "Expected property name or '}' in JSON at position 1 (line 1 column 2)",
        ),
        ("[1,]", "Unexpected token ']', \"[1,]\" is not valid JSON"),
        (
            "{\"a\":1,}",
            "Expected double-quoted property name in JSON at position 7 (line 1 column 8)",
        ),
        (
            "{\"a\"}",
            "Expected ':' after property name in JSON at position 4 (line 1 column 5)",
        ),
        (
            "{\"a\" 1}",
            "Expected ':' after property name in JSON at position 5 (line 1 column 6)",
        ),
        (
            "{\"a\":}",
            "Unexpected token '}', \"{\"a\":}\" is not valid JSON",
        ),
        (
            "[1 2]",
            "Expected ',' or ']' after array element in JSON at position 3 (line 1 column 4)",
        ),
        (
            "{\"a\":1 \"b\":2}",
            "Expected ',' or '}' after property value in JSON at position 7 (line 1 column 8)",
        ),
        ("undefined", "\"undefined\" is not valid JSON"),
        (
            "<html>",
            "Unexpected token '<', \"<html>\" is not valid JSON",
        ),
        (
            "<!DOCTYPE html><html><head></head></html>",
            "Unexpected token '<', \"<!DOCTYPE \"... is not valid JSON",
        ),
        ("nul", "Unexpected end of JSON input"),
        ("tru", "Unexpected end of JSON input"),
        (
            "truex",
            "Unexpected non-whitespace character after JSON at position 4 (line 1 column 5)",
        ),
        (
            "01",
            "Unexpected number in JSON at position 1 (line 1 column 2)",
        ),
        (
            "-",
            "No number after minus sign in JSON at position 1 (line 1 column 2)",
        ),
        (
            "1.",
            "Unterminated fractional number in JSON at position 2 (line 1 column 3)",
        ),
        (
            "1e",
            "Exponent part is missing a number in JSON at position 2 (line 1 column 3)",
        ),
        (
            "1e+",
            "Exponent part is missing a number in JSON at position 3 (line 1 column 4)",
        ),
        (".5", "Unexpected token '.', \".5\" is not valid JSON"),
        ("+1", "Unexpected token '+', \"+1\" is not valid JSON"),
        (
            "\"abc",
            "Unterminated string in JSON at position 4 (line 1 column 5)",
        ),
        (
            "\"a\nb\"",
            "Bad control character in string literal in JSON at position 2 (line 1 column 3)",
        ),
        (
            "\"\\x\"",
            "Bad escaped character in JSON at position 2 (line 1 column 3)",
        ),
        (
            "\"\\u12\"",
            "Bad Unicode escape in JSON at position 5 (line 1 column 6)",
        ),
        (
            "\"\\u12G4\"",
            "Bad Unicode escape in JSON at position 5 (line 1 column 6)",
        ),
        (
            "1 2",
            "Unexpected non-whitespace character after JSON at position 2 (line 1 column 3)",
        ),
        (
            "{} x",
            "Unexpected non-whitespace character after JSON at position 3 (line 1 column 4)",
        ),
        (
            "[1",
            "Expected ',' or ']' after array element in JSON at position 2 (line 1 column 3)",
        ),
        (
            "{\"a\":1",
            "Expected ',' or '}' after property value in JSON at position 6 (line 1 column 7)",
        ),
        ("{\"a\":", "Unexpected end of JSON input"),
        (
            "{\"a\"",
            "Expected ':' after property name in JSON at position 4 (line 1 column 5)",
        ),
        (
            "{\"a",
            "Unterminated string in JSON at position 3 (line 1 column 4)",
        ),
        ("NaN", "\"NaN\" is not valid JSON"),
        ("Infinity", "\"Infinity\" is not valid JSON"),
        (
            "\n\n  x",
            "Unexpected token 'x', \"\n\n  x\" is not valid JSON",
        ),
        (
            "[\n1,\n}",
            "Unexpected token '}', \"[\n1,\n}\" is not valid JSON",
        ),
        (
            "\"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\" x",
            "Unexpected non-whitespace character after JSON at position 83 (line 1 column 84)",
        ),
        (
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "Unexpected token 'a', \"aaaaaaaaaa\"... is not valid JSON",
        ),
        (
            "{\"k\":\"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\" ,x}",
            "Expected double-quoted property name in JSON at position 59 (line 1 column 60)",
        ),
        ("[object Object]", "\"[object Object]\" is not valid JSON"),
        (
            "-x",
            "No number after minus sign in JSON at position 1 (line 1 column 2)",
        ),
        (
            "1.x",
            "Unterminated fractional number in JSON at position 2 (line 1 column 3)",
        ),
        ("\"\\", "Unexpected end of JSON input"),
        ("é", "Unexpected token 'é', \"é\" is not valid JSON"),
        (
            "{\"a\":1,\"b\":}",
            "Unexpected token '}', \"{\"a\":1,\"b\":}\" is not valid JSON",
        ),
        ("[,1]", "Unexpected token ',', \"[,1]\" is not valid JSON"),
        (
            "null x",
            "Unexpected non-whitespace character after JSON at position 5 (line 1 column 6)",
        ),
        (
            "\"\t\"",
            "Bad control character in string literal in JSON at position 1 (line 1 column 2)",
        ),
        (
            "{\"a\":1,b}",
            "Expected double-quoted property name in JSON at position 7 (line 1 column 8)",
        ),
        (" ", "Unexpected end of JSON input"),
        (
            "{,}",
            "Expected property name or '}' in JSON at position 1 (line 1 column 2)",
        ),
        (
            "[1,2",
            "Expected ',' or ']' after array element in JSON at position 4 (line 1 column 5)",
        ),
        (
            "1a",
            "Unexpected non-whitespace character after JSON at position 1 (line 1 column 2)",
        ),
    ];
    for (text, expected) in rows {
        let source = format!("JSON.parse({text:?})");
        let error = crate::eval_fresh(&source).expect_err(text);
        assert_eq!(error.message, *expected, "{text}");
    }
}
