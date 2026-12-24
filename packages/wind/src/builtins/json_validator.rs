// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::error::JsError;

/// Checks that `input` is one JSON primitive with no leading or trailing whitespace.
pub(crate) fn validate_json_primitive(input: &str) -> Result<(), JsError> {
    super::validate_json_primitive_impl(input)
}
