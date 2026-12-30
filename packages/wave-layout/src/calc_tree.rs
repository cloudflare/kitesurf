// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A stored calc() tree that resolves against a percentage basis without Stylo.

use sand::values::calc::CalcNode as SandCalcNode;

/// A length-percentage expression kept until its percentage basis is known.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct CalcTree {
    node: SandCalcNode,
}

impl CalcTree {
    /// Wrap a Sand calc node, rejecting the `calc-size()` form its own path handles.
    pub(crate) fn from_sand(node: &SandCalcNode) -> Option<Self> {
        match node {
            SandCalcNode::CalcSize { .. } => None,
            _ => Some(Self { node: node.clone() }),
        }
    }

    /// The `(px, pct)` of a bare linear node, if this tree is one.
    pub(crate) fn linear(&self) -> Option<(f32, f32)> {
        match &self.node {
            SandCalcNode::Linear { px, pct } => Some((*px, *pct)),
            _ => None,
        }
    }

    /// Resolve against a percentage basis in pixels.
    pub(crate) fn resolve(&self, basis: f32) -> f32 {
        self.node.resolve(basis, 0.0)
    }
}

#[cfg(test)]
mod tests;
