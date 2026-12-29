// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Own-slot validation for Array Iterator instances.

use super::*;

    let own = receiver.as_object().is_some_and(|id| {
    });
    if own {
        Ok(())
    } else {
        Err(err(
            ErrorKind::TypeError,
            "Array Iterator next called on incompatible receiver",
        ))
    }
}
