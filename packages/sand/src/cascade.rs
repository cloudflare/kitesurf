// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Cascade resolution, origin/layer/scope ordering, and style sharing.

use crate::computed::{StyleId, StylePool};
use crate::dom::{DomView, FontMetrics, MediaEnv};
use crate::limits::SandConfig;

/// Resolved per-document styles indexed by flat node index.
#[derive(Clone, Debug, Default)]
pub struct DocumentStyles {
    pub pool: StylePool,
    pub node_styles: Vec<StyleId>,
}

impl DocumentStyles {
    #[inline]
    pub fn style_for(&self, node_idx: usize) -> StyleId {
        self.node_styles
            .get(node_idx)
            .copied()
            .unwrap_or(StyleId::INITIAL)
    }
}

/// Resolve styles for all elements in a DOM view. Phase 0 baseline stub.
pub fn resolve_document<D: DomView, M: MediaEnv, F: FontMetrics>(
    dom: &D,
    _media: &M,
    _fonts: &F,
    _config: &SandConfig,
    _author_sheets: &[&str],
) -> DocumentStyles {
    let pool = StylePool::new();
    let initial = pool.initial_id();
    let node_styles = vec![initial; dom.node_count()];
    DocumentStyles { pool, node_styles }
}
