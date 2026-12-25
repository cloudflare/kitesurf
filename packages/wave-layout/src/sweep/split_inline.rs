// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Inline elements split by a block child. The old box tree keeps one anonymous block for each
//! line run and one for the blocks; the sweep lays out the line runs there and the blocks itself.

use style::selector_parser::PseudoElement;
use wave_dom::NodeId;

use super::styles::Role;
use super::walk::Sweep;
use crate::style_extract::PositionKind;

/// How many inline elements may be open around a block inside one.
const MAX_SPLIT_DEPTH: usize = 8;

impl Sweep<'_, '_> {
    /// The inline elements around `node` up to `container`, outermost first, when they may be
    /// split by a block. `Err` refuses the run.
    pub(super) fn split_chain(
        &mut self,
        container: NodeId,
        node: NodeId,
        style: u32,
    ) -> Result<Vec<NodeId>, ()> {
        let doc = self.doc;
        let mut at = doc.links(node).and_then(|links| links.parent);
        // A block that the container holds directly has no inline element around it.
        if at == Some(container) {
            return Ok(Vec::new());
        }
        let (mode, dir) = {
            let own = &self.styles.get(style).style;
            (own.writing_mode, own.direction)
        };
        let mut chain = Vec::new();
        while let Some(parent) = at {
            if parent == container {
                break;
            }
            let el = doc.element(parent).ok_or(())?;
            let id = self.styles.of(el).ok_or(())?;
            let (role, bad) = {
                let entry = self.styles.get(id);
                let own = &entry.style;
                let bad = entry.role == Role::Inline
                    && (own.position != PositionKind::Static
                        || own.z_index().is_some()
                        || own.opacity() != 1.0
                        || own.has_transform()
                        || own.has_will_change_stacking()
                        || own.is_multicol()
                        || own.writing_mode != mode
                        || own.direction != dir);
                (entry.role, bad)
            };
            match role {
                Role::Contents => {}
                Role::Inline => {
                    if chain.len() >= MAX_SPLIT_DEPTH {
                        return Err(());
                    }
                    if bad
                        || self.styles.has_first_styles(parent)
                        || self
                            .styles
                            .pseudo_of(id, parent, PseudoElement::Before)
                            .is_some()
                        || self
                            .styles
                            .pseudo_of(id, parent, PseudoElement::After)
                            .is_some()
                    {
                        return Err(());
                    }
                    chain.push(parent);
                }
                _ => return Err(()),
            }
            at = doc.links(parent).and_then(|links| links.parent);
        }
        chain.reverse();
        Ok(chain)
    }

    /// The old box child of `container` that holds `block`, when it is a split wrapper.
    pub(super) fn split_block_box(&self, container: NodeId, block: NodeId) -> Option<crate::BoxId> {
        let layout = self.islands.layout;
        let boxes = layout.boxes;
        let container_box = layout.box_id(container)?;
        let mut at = layout.box_id(block)?;
        for _ in 0..64 {
            let node = boxes.get(at)?;
            if node.parent == Some(container_box) {
                return Some(at);
            }
            at = node.parent?;
        }
        None
    }
}
