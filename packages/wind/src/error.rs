// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Source spans and engine error types.

use core::fmt;
use core::ops::{Deref, DerefMut};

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

/// Engine-level error fields, boxed so `Result` values stay a pointer wide.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JsErrorInner {
    pub kind: ErrorKind,
    pub message: String,
    pub span: Option<Span>,
    /// Stack text read from an uncaught Error object, when the host provided one.
    pub stack: Option<String>,
}

/// Engine-level error carrying kind, message, and optional source span.
#[derive(Clone, PartialEq, Eq)]
pub struct JsError(Box<JsErrorInner>);

impl Deref for JsError {
    type Target = JsErrorInner;

    fn deref(&self) -> &JsErrorInner {
        &self.0
    }
}

impl DerefMut for JsError {
    fn deref_mut(&mut self) -> &mut JsErrorInner {
        &mut self.0
    }
}

impl fmt::Debug for JsError {
    #[optimize(size)]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JsError")
            .field("kind", &self.0.kind)
            .field("message", &self.0.message)
            .field("span", &self.0.span)
            .field("stack", &self.0.stack)
            .finish()
    }
}

impl JsError {
    /// Creates a new error with no source span.
    #[cold]
    #[inline(never)]
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self::with_details(kind, message, None, None)
    }

    /// Creates a `SyntaxError` anchored at `span`.
    #[cold]
    pub fn syntax(message: impl Into<String>, span: Span) -> Self {
        Self::with_details(ErrorKind::SyntaxError, message, Some(span), None)
    }

    /// Creates an error from all of its fields.
    #[optimize(size)]
    pub fn with_details(
        kind: ErrorKind,
        message: impl Into<String>,
        span: Option<Span>,
        stack: Option<String>,
    ) -> Self {
        Self(Box::new(JsErrorInner {
            kind,
            message: message.into(),
            span,
            stack,
        }))
    }

    /// Consumes the error and returns its message.
    pub fn into_message(self) -> String {
        self.0.message
    }

    /// Consumes the error and returns all of its fields.
    #[optimize(size)]
    pub fn into_parts(self) -> (ErrorKind, String, Option<Span>, Option<String>) {
        let JsErrorInner {
            kind,
            message,
            span,
            stack,
        } = *self.0;
        (kind, message, span, stack)
    }
}

/// Creates an error with a static message, through one cold non-generic entry point.
#[cold]
#[inline(never)]
pub(crate) fn error(kind: ErrorKind, text: &'static str) -> JsError {
    JsError::new(kind, text)
}

/// Builds an error by joining static/runtime string parts without `core::fmt`.
#[cold]
#[inline(never)]
#[optimize(size)]
pub(crate) fn error_parts(kind: ErrorKind, parts: &[&str]) -> JsError {
    let cap = parts.iter().map(|part| part.len()).sum();
    let mut message = String::with_capacity(cap);
    for part in parts {
        message.push_str(part);
    }
    JsError::new(kind, message)
}

/// Builds an error from a static prefix, a runtime middle and a static suffix.
#[cold]
#[inline(never)]
#[optimize(size)]
pub(crate) fn error_wrap(
    kind: ErrorKind,
    prefix: &'static str,
    middle: &str,
    suffix: &'static str,
) -> JsError {
    error_parts(kind, &[prefix, middle, suffix])
}

impl fmt::Display for JsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}: {}", self.kind, self.message)
    }
}

impl std::error::Error for JsError {}
