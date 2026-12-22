// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Source text recorded on chunks for `Function.prototype.toString`.

use std::sync::Arc;

use super::{Chunk, ChunkArena, ChunkStorage};

impl Chunk {
    /// Slices the recorded source text for this chunk's function span.
    pub fn source_text(&self) -> Option<&str> {
        let (source, span) = self.text.as_ref()?;
        source.get(span.start as usize..span.end as usize)
    }
}

impl ChunkArena {
    /// Records `source` and the function span for resident chunks at or after `first`.
    pub fn set_source_text(&mut self, first: usize, source: &Arc<str>) {
        for chunk in self.chunks.iter_mut().skip(first) {
            let ChunkStorage::Resident(body) = &chunk.storage else {
                continue;
            };
            let span = body.text_span;
            if span.end > span.start && span.end != u32::MAX {
                chunk.text = Some((Arc::clone(source), span));
            }
        }
    }
}
