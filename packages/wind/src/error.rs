// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Source spans and engine error types.

use core::fmt;

/// Byte-offset span within a UTF-8 JavaScript source buffer.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Span {
    pub start: u32,
    pub end: u32,
}

impl Span {
    /// Constructs a span covering `[start, end)`.
    #[inline]
    pub const fn new(start: u32, end: u32) -> Self {
        Self { start, end }
    }

    /// The position where the span begins, without its text.
    #[inline]
    pub const fn point(self) -> Self {
        Self::new(self.start, self.start)
    }
}

/// Native ECMAScript error kinds.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ErrorKind {
    Error,
    SyntaxError,
    TypeError,
    ReferenceError,
    RangeError,
    UriError,
    EvalError,
    AggregateError,
    InternalError,
}

/// Engine-level error carrying kind, message, and optional source span.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JsError {
    pub kind: ErrorKind,
    pub message: String,
    pub span: Option<Span>,
    /// Stack text read from an uncaught Error object, when the host provided one.
    pub stack: Option<String>,
}

impl JsError {
    /// Creates a new error with no source span.
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            span: None,
            stack: None,
        }
    }

    /// Creates a `SyntaxError` anchored at `span`.
    pub fn syntax(message: impl Into<String>, span: Span) -> Self {
        Self {
            kind: ErrorKind::SyntaxError,
            message: message.into(),
            span: Some(span),
            stack: None,
        }
    }
}

impl fmt::Display for JsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}: {}", self.kind, self.message)
    }
}

impl std::error::Error for JsError {}
