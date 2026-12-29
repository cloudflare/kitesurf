// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Source spans and engine error types.

use core::fmt;
use core::ops::{Deref, DerefMut};
use alloc::borrow::{Cow, ToOwned};
use alloc::boxed::Box;
use alloc::string::String;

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

    /// Whether `other` lies within this span.
    /// Both endpoints count, so a point at either end is inside.
    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        self.start <= other.start && other.end <= self.end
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

/// Fatal, uncatchable VM termination reason that unwinds past all JS handlers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TerminationReason {
    /// Execution fuel budget exhausted.
    FuelExhausted,
    /// Heap or allocation memory budget exhausted.
    MemoryLimit,
    /// VM was poisoned by a Rust panic unwind.
    Poisoned,
    /// A crossing stack overflow ended a custom element callback.
    CrossingStack,
}

/// Error message text that borrows static literals and owns runtime text.
#[derive(Clone, PartialEq, Eq)]
pub struct JsMessage(Cow<'static, str>);

impl JsMessage {
    /// Returns the message text.
    #[inline]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Copies the text into a `String`, which existing callers of the field expect.
    #[allow(clippy::should_implement_trait)]
    #[inline]
    pub fn clone(&self) -> String {
        self.as_str().to_owned()
    }
}

impl Default for JsMessage {
    fn default() -> Self {
        Self(Cow::Borrowed(""))
    }
}

impl Deref for JsMessage {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

impl PartialEq<str> for JsMessage {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl PartialEq<&str> for JsMessage {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl fmt::Debug for JsMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

impl fmt::Display for JsMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Engine-level error fields, boxed so `Result` values stay a pointer wide.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JsErrorInner {
    pub kind: ErrorKind,
    pub message: JsMessage,
    pub span: Option<Span>,
    /// Stack text read from an uncaught Error object, when the host provided one.
    pub stack: Option<String>,
}

impl Drop for JsErrorInner {
    #[cold]
    #[inline(never)]
    fn drop(&mut self) {
        self.message = JsMessage::default();
        self.stack = None;
    }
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

    /// Creates an error whose message is a static literal, without copying it.
    #[cold]
    #[inline(never)]
    pub fn from_static(kind: ErrorKind, message: &'static str) -> Self {
        Self::with_message(kind, JsMessage(Cow::Borrowed(message)), None, None)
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
        Self::with_message(kind, JsMessage(Cow::Owned(message.into())), span, stack)
    }

    #[optimize(size)]
    fn with_message(
        kind: ErrorKind,
        message: JsMessage,
        span: Option<Span>,
        stack: Option<String>,
    ) -> Self {
        Self(Box::new(JsErrorInner {
            kind,
            message,
            span,
            stack,
        }))
    }

    /// Consumes the error and returns its message.
    pub fn into_message(mut self) -> String {
        core::mem::take(&mut self.0.message).0.into_owned()
    }

    /// Consumes the error and returns all of its fields.
    #[optimize(size)]
    pub fn into_parts(mut self) -> (ErrorKind, String, Option<Span>, Option<String>) {
        let kind = self.0.kind;
        let message = core::mem::take(&mut self.0.message).0.into_owned();
        let span = self.0.span;
        let stack = self.0.stack.take();
        (kind, message, span, stack)
    }
}

/// Creates an error with a static message, through one cold non-generic entry point.
#[cold]
#[inline(never)]
pub(crate) fn error(kind: ErrorKind, text: &'static str) -> JsError {
    JsError::from_static(kind, text)
}

/// Creates a `RangeError` with a static message.
#[cold]
#[inline(never)]
pub(crate) fn range_error(text: &'static str) -> JsError {
    error(ErrorKind::RangeError, text)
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

fn decimal_digits(mut n: u64, buf: &mut [u8; 20]) -> usize {
    let mut index = buf.len();
    loop {
        index -= 1;
        buf[index] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    index
}

/// Appends `n` in decimal without `core::fmt`.
#[inline(never)]
#[optimize(size)]
pub(crate) fn push_u64(out: &mut String, n: u64) {
    let mut buf = [0u8; 20];
    let start = decimal_digits(n, &mut buf);
    for &byte in &buf[start..] {
        out.push(char::from(byte));
    }
}

/// Appends `n` in decimal without `core::fmt`.
#[inline(never)]
#[optimize(size)]
pub(crate) fn push_i64(out: &mut String, n: i64) {
    if n < 0 {
        out.push('-');
    }
    push_u64(out, n.unsigned_abs());
}

/// Appends `n` zero-padded to `width` decimal digits.
#[inline(never)]
#[optimize(size)]
pub(crate) fn push_padded_u32(out: &mut String, n: u32, width: usize) {
    let mut buf = [0u8; 20];
    let start = decimal_digits(u64::from(n), &mut buf);
    for _ in buf.len() - start..width {
        out.push('0');
    }
    for &byte in &buf[start..] {
        out.push(char::from(byte));
    }
}

impl ErrorKind {
    /// Returns the variant name, matching its derived `Debug` output.
    fn name(self) -> &'static str {
        match self {
            Self::Error => "Error",
            Self::SyntaxError => "SyntaxError",
            Self::TypeError => "TypeError",
            Self::ReferenceError => "ReferenceError",
            Self::RangeError => "RangeError",
            Self::UriError => "UriError",
            Self::EvalError => "EvalError",
            Self::AggregateError => "AggregateError",
            Self::InternalError => "InternalError",
        }
    }
}

impl fmt::Display for JsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Write::write_str(f, self.kind.name())?;
        fmt::Write::write_str(f, ": ")?;
        fmt::Write::write_str(f, &self.message)
    }
}

impl core::error::Error for JsError {}
