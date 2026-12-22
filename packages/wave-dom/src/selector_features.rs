// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Which selectors of a sheet let a change of one element restyle others that are not inside it.
//! A change without a snapshot has to mark those by hand.

use selectors::parser::{Combinator, Component};
use selectors::visitor::SelectorVisitor;
use style::stylesheets::{AllRules, CssRule, CustomMediaMap, Stylesheet};

use crate::{Document, SelectorImpl, SelectorList};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct SelectorFeatures {
    /// A `:has()`. What it anchors can be anywhere around the change, so all of the page has to
    /// match again.
    pub(crate) has_relative: bool,
    /// A `+`, a `~` or an `:nth-child(… of …)`. Other structural pseudo-classes only depend on the
    /// list of children, which has its own way to restyle them.
    pub(crate) has_sibling: bool,
}

impl SelectorVisitor for SelectorFeatures {
    type Impl = SelectorImpl;

    fn visit_complex_selector(&mut self, combinator_to_right: Option<Combinator>) -> bool {
        self.has_sibling |= combinator_to_right.is_some_and(|combinator| combinator.is_sibling());
        true
    }

    fn visit_simple_selector(&mut self, component: &Component<SelectorImpl>) -> bool {
        self.has_relative |= matches!(component, Component::Has(_));
        self.has_sibling |= matches!(component, Component::NthOf(_));
        true
    }
}

impl SelectorFeatures {
    fn add(&mut self, selectors: &SelectorList) {
        for selector in selectors.slice() {
            selector.visit(self);
        }
    }
}

impl Document {
    /// Look at every rule of `sheet`, also below conditions that do not apply now.
    /// The text of the sheet would not do: a `+` in `calc()` or in a URL selects nothing.
    pub(crate) fn selector_features(&self, sheet: &Stylesheet) -> SelectorFeatures {
        let guard = self.shared_lock.read();
        let custom_media = CustomMediaMap::default();
        let contents = sheet.contents.read_with(&guard);
        let device = self.stylist.device();
        let mut found = SelectorFeatures::default();
        for rule in contents.iter_rules::<AllRules, _>(device, &custom_media, &guard) {
            match rule {
                CssRule::Style(rule) => found.add(&rule.read_with(&guard).selectors),
                CssRule::Scope(rule) => {
                    let bounds = [&rule.bounds.start, &rule.bounds.end];
                    bounds
                        .into_iter()
                        .flatten()
                        .for_each(|list| found.add(list));
                }
                _ => {}
            }
        }
        found
    }
}

#[cfg(test)]
mod tests;
