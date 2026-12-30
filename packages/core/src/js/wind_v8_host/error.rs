// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Runtime errors crossing the Wind/V8 boundary with their original V8 objects.

use wasm_bindgen::{JsCast as _, JsValue};
use wind::error::{ErrorKind, JsError};

use super::backend::js_error_from_v8;
use super::glue;
use super::handles::SharedRef;
use crate::js::wind_eval::{FormattedError, line_column};

#[derive(Clone, Debug)]
pub(crate) struct RuntimeError {
    pub kind: ErrorKind,
    pub stack: String,
    pub message: String,
    pub v8_error: Option<JsValue>,
}

impl RuntimeError {
    pub(crate) fn from_js(
        error: &JsError,
        source: Option<(&str, &str)>,
        shared: Option<&SharedRef>,
    ) -> Self {
        let v8_error = shared.and_then(|shared| shared.borrow_mut().take_v8_error(error));
        Self::build(error, source, v8_error)
    }

    pub(crate) fn from_v8(shared: &SharedRef, value: &JsValue) -> Self {
        let error = js_error_from_v8(value);
        // A bridged Wind error is a Proxy, not a V8 Error; rebuild it instead of rethrowing.
        let bridged = shared.borrow().proxy_wind_value(value).is_some();
        let v8_error = (!bridged).then(|| value.clone());
        Self::build(&error, None, v8_error)
    }

    fn build(error: &JsError, source: Option<(&str, &str)>, v8_error: Option<JsValue>) -> Self {
        let located = source.and_then(|(text, _)| {
            error
                .span
                .map(|span| line_column(text, span.start as usize))
        });
        let message = match located {
            Some((line, column)) if error.kind == ErrorKind::SyntaxError => {
                format!("{} (line {line}, column {column})", error.message)
            }
            _ => error.message.clone(),
        };
        let described =
            JsError::with_details(error.kind, message.clone(), error.span, error.stack.clone());
        let stack = if let Some(stack) = error.stack.as_deref() {
            stack.to_owned()
        } else if let Some((text, url)) = source {
            let url = if url.is_empty() { "<inline>" } else { url };
            FormattedError::at_source(&described, text, url).stack
        } else {
            FormattedError::from_js_error(&described).stack
        };
        Self {
            kind: error.kind,
            stack,
            message,
            v8_error,
        }
    }

    pub(crate) fn busy() -> Self {
        Self {
            kind: ErrorKind::InternalError,
            stack: "InternalError: wind runtime re-entered".to_owned(),
            message: "wind runtime re-entered".to_owned(),
            v8_error: None,
        }
    }

    pub(crate) fn disposed() -> Self {
        Self {
            kind: ErrorKind::InternalError,
            stack: "InternalError: wind realm disposed".to_owned(),
            message: "wind realm disposed".to_owned(),
            v8_error: None,
        }
    }

    pub(crate) fn poisoned() -> Self {
        Self {
            kind: ErrorKind::InternalError,
            stack: "InternalError: wind realm poisoned".to_owned(),
            message: "wind realm poisoned".to_owned(),
            v8_error: None,
        }
    }
}

/// Defines the `stack` of an error, which scripts can write but not enumerate.
fn define_stack(error: &JsValue, stack: &str) {
    let none = JsValue::UNDEFINED;
    let (yes, no) = (JsValue::TRUE, JsValue::FALSE);
    let stack = JsValue::from_str(stack);
    let descriptor = glue::descriptor(1 | 8 | 16 | 32, &stack, &none, &none, &yes, &no, &yes);
    let _ = js_sys::Reflect::define_property::<JsValue>(
        error.unchecked_ref(),
        &"stack".into(),
        &descriptor,
    );
}

pub(crate) fn error_to_js(error: &RuntimeError) -> JsValue {
    if let Some(v8) = &error.v8_error {
        return v8.clone();
    }
    let value: JsValue = match error.kind {
        ErrorKind::SyntaxError => js_sys::SyntaxError::new(&error.message).into(),
        ErrorKind::TypeError => js_sys::TypeError::new(&error.message).into(),
        ErrorKind::ReferenceError => js_sys::ReferenceError::new(&error.message).into(),
        ErrorKind::RangeError => js_sys::RangeError::new(&error.message).into(),
        ErrorKind::UriError => js_sys::UriError::new(&error.message).into(),
        ErrorKind::EvalError => js_sys::EvalError::new(&error.message).into(),
        ErrorKind::AggregateError => {
            js_sys::AggregateError::new_with_message(&[], &error.message).into()
        }
        ErrorKind::Error | ErrorKind::InternalError => js_sys::Error::new(&error.message).into(),
    };
    // Always use the Wind stack format; V8's stack was captured inside wasm-glue.
    if !error.stack.is_empty() {
        define_stack(&value, &error.stack);
    }
    value
}
