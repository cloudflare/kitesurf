// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! One-crossing serialization of plain JS values through JSON.parse.

use serde::Serialize;
use wasm_bindgen::prelude::*;

/// Serializes `value` to JSON and parses it into one JS value, replacing serde-wasm-bindgen's
/// per-field property and string crossings. `None` fields must be skipped, and floats must be
/// finite or widened to `f64`.
pub(crate) fn to_js<T: Serialize + ?Sized>(value: &T) -> Result<JsValue, JsError> {
    let json = serde_json::to_string(value).map_err(|error| JsError::new(&error.to_string()))?;
    js_sys::JSON::parse(&json)
        .map_err(|_| JsError::new("serialize to JS: JSON.parse rejected serialized JSON"))
}
