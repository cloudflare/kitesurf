// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Restyles for media queries that a new viewport or color scheme makes true or false. Most of
//! them hold rules for a few elements, and matching all of the page again for those costs as much
//! as its first styles.

use style::device::Device;
use style::shared_lock::{SharedRwLockReadGuard, StylesheetGuards};
use style::stylesheets::OriginSet;

use crate::sand_media::{make_media_data, plan_media_restyle, MediaRestyle};
use crate::style_device::sand_media_env;
use crate::{Document, NodeId};
use crate::{NODE_STYLE_DESCENDANT_DIRTY, NODE_STYLE_DIRTY, NODE_STYLE_SUBTREE_DIRTY};

/// The elements that rules switched by a media change match.
pub(crate) struct FlippedRules(Vec<NodeId>);

impl Document {
    /// Whether the styles are those of the current rules and elements. If they are not, an element
    /// can have styles from a rule that it no longer matches.
    pub(crate) fn has_settled_styles(&self) -> bool {
        let dirty = NODE_STYLE_DIRTY | NODE_STYLE_DESCENDANT_DIRTY | NODE_STYLE_SUBTREE_DIRTY;
        let links = self.links(self.root());
        !self.full_restyle_needed
            && !self.stylist.stylesheets_have_changed()
            && self.style_snapshots.is_none()
            && links.is_some_and(|links| links.flags() & dirty == 0)
    }

    /// The rules that apply on only one of the devices, or `None` if they need a full restyle.
    pub(crate) fn flipped_rules(
        &self,
        origins: OriginSet,
        _guard: &SharedRwLockReadGuard,
        old_device: &Device,
    ) -> Option<FlippedRules> {
        if origins != OriginSet::ORIGIN_AUTHOR || self.has_shadow_roots() {
            return None;
        }
        let old_env = sand_media_env(old_device);
        let new_env = make_media_data(
            self.viewport,
            self.quirks_mode,
            self.is_print_media(),
            self.is_dark_color_scheme(),
            self.media_features(),
        );
        let driver = self.styles.borrow();
        let selectors = driver.sheets().changed_media_selectors(&old_env, &new_env);
        let plan = plan_media_restyle(
            self,
            driver.document_styles(),
            selectors,
            &old_env,
            &new_env,
        );
        match plan {
            MediaRestyle::All => None,
            MediaRestyle::Nothing | MediaRestyle::ViewportUnits(_) => {
                Some(FlippedRules(Vec::new()))
            }
            MediaRestyle::Elements(nodes) => Some(FlippedRules(nodes)),
        }
    }

    /// Restyle the elements that `rules` match. The stylist reads its sheets again here and not
    /// before the next style resolution, so that later changes are judged by the new rules.
    pub(crate) fn restyle_flipped(&mut self, rules: &FlippedRules) {
        let guard = self.shared_lock.read();
        self.stylist.flush(&StylesheetGuards::same(&guard));
        drop(guard);
        if rules.0.is_empty() {
            return;
        }
        for &id in &rules.0 {
            self.mark_node_dirty(id, true, false);
        }
        // Stylo marks the way to elements with viewport units from the root element down, and the
        // walk up from an element stops at such a mark, before it gets to the document.
        self.set_node_flags(self.root(), NODE_STYLE_DESCENDANT_DIRTY);
    }
}

#[cfg(test)]
mod tests;
