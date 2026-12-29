// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Errors of `JSON.parse`, in the words that V8 uses.

use alloc::format;
use alloc::borrow::ToOwned;
use alloc::string::String;

use crate::error::{ErrorKind, JsError};

/// How much of the source V8 prints on each side of a token.
const CONTEXT: usize = 10;
/// Texts that come from converting a value which is not JSON, printed as a whole.
const CONVERTED: [&str; 4] = ["NaN", "Infinity", "undefined", "[object Object]"];

fn syntax_error(message: String) -> JsError {
    JsError::new(ErrorKind::SyntaxError, message)
}

/// The error for `what` at the byte `at` of `input`.
#[cold]
#[inline(never)]
pub(super) fn fault(input: &str, what: &str, at: usize) -> JsError {
    let before = &input[..input.floor_char_boundary(at)];
    let position = before.encode_utf16().count();
    let line_start = before
        .rfind(['\n', '\r'])
        .map_or(0, |line_break| line_break + 1);
    let breaks = before.matches(['\n', '\r']).count() - before.matches("\r\n").count();
    let (line, column) = (breaks + 1, before[line_start..].encode_utf16().count() + 1);
    let place = if what.ends_with("JSON") {
        ""
    } else {
        " in JSON"
    };
    syntax_error(format!(
        "{what}{place} at position {position} (line {line} column {column})"
    ))
}

/// The error for a token at the byte `at` of `input` that cannot start or continue a value.
#[cold]
#[inline(never)]
pub(super) fn unexpected_token(input: &str, at: usize) -> JsError {
    let at = input.floor_char_boundary(at);
    let Some(token) = input[at..].chars().next() else {
        return syntax_error("Unexpected end of JSON input".to_owned());
    };
    match token {
        '-' | '0'..='9' => return fault(input, "Unexpected number", at),
        '"' => return fault(input, "Unexpected string", at),
        _ if CONVERTED.contains(&input) => {
            return syntax_error(format!("\"{input}\" is not valid JSON"));
        }
        _ => {}
    }
    let head = input[..at].char_indices().rev().nth(CONTEXT - 1);
    let tail = input[at..].char_indices().nth(CONTEXT);
    let is_short = input.chars().nth(2 * CONTEXT).is_none();
    let start = head.map_or(0, |(index, _)| index);
    let end = tail.map_or(input.len(), |(index, _)| at + index);
    let (start, end) = if is_short {
        (0, input.len())
    } else {
        (start, end)
    };
    let cut = |is_cut: bool| if is_cut { "..." } else { "" };
    let (before, after) = (cut(start > 0), cut(end < input.len()));
    let text = &input[start..end];
    syntax_error(format!(
        "Unexpected token '{token}', {before}\"{text}\"{after} is not valid JSON"
    ))
}

#[cfg(test)]
#[path = "json_errors_tests.rs"]
mod tests;
