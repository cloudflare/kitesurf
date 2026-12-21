// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Runtime errors crossing the Wind/V8 boundary with their original V8 objects.

use js_sys::Reflect;
use wasm_bindgen::JsValue;
use wind::error::{ErrorKind, JsError};

use super::backend::js_error_from_v8;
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
        let described = JsError {
            kind: error.kind,
            message: message.clone(),
            span: error.span,
        };
        let stack = match source {
            Some((text, url)) if !url.is_empty() => {
                FormattedError::at_source(&described, text, url).stack
            }
            _ => FormattedError::from_js_error(&described).stack,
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
}

fn set_string_prop(target: &JsValue, key: &str, value: &str) {
    let _ = Reflect::set(target, &JsValue::from_str(key), &JsValue::from_str(value));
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
    if error.kind == ErrorKind::InternalError {
        set_string_prop(&value, "name", "InternalError");
    }
    // Keep a Wind source location; plain messages keep V8's generated stack.
    if error.stack.contains('\n') || error.kind == ErrorKind::InternalError {
        set_string_prop(&value, "stack", &error.stack);
    }
    value
}
