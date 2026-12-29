// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Source text recorded on chunks for `Function.prototype.toString` and stack traces.


use crate::error::Span;


/// Script code without functions keeps a source up to this size for the lines in stacks. A
/// longer one is mostly data, which nothing else needs once it has run.
const MAX_LONE_SOURCE_BYTES: usize = 64 * 1024;

impl ChunkArena {
            return;
        }
    }
}

    span.end > span.start && span.end != u32::MAX
}
