// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Mapping from `temporal_rs` errors to wind's JavaScript errors.

use temporal_rs::TemporalError;
use temporal_rs::error::ErrorKind as TemporalErrorKind;

use crate::error::{ErrorKind, JsError};

/// Converts a `temporal_rs` error into the corresponding JavaScript error.
#[optimize(size)]
pub(crate) fn temporal_error(error: TemporalError) -> JsError {
    let message = error.into_message();
    let kind = match error.kind() {
        TemporalErrorKind::Range | TemporalErrorKind::Syntax => ErrorKind::RangeError,
        TemporalErrorKind::Type => ErrorKind::TypeError,
        TemporalErrorKind::Generic => ErrorKind::Error,
        TemporalErrorKind::Assert => ErrorKind::InternalError,
    };
    JsError::new(kind, message)
}
