// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Which selectors of a sheet let a change of one element restyle others that are not inside it.
//! A change without a snapshot has to mark those by hand.

use selectors::parser::{AnPlusB, Combinator, Component, NthType, RelativeSelector, SelectorList};
use selectors::visitor::SelectorVisitor;
use style::stylesheets::{AllRules, CssRule, CustomMediaMap, Stylesheet};

use crate::{Document, SelectorImpl};

/// How close to the end of its siblings an element has to be for a selector to tell it from those
/// before it. 0 stands for no selector that counts from there, and `u32::MAX` for any distance.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct EndReach {
    pub(crate) child: u32,
    pub(crate) of_type: u32,
}

impl EndReach {
    pub(crate) const UNBOUNDED: Self = Self {
        child: u32::MAX,
        of_type: u32::MAX,
    };

    /// `n+3` matches all but the last two and `-n+3` only the last three, so both reach to the
    /// third. A larger step such as `2n` selects some of the siblings at any distance.
    fn of(ty: NthType, AnPlusB(step, offset): AnPlusB) -> Self {
        let reach = if step > 1 {
            u32::MAX
        } else {
            u32::try_from(offset).unwrap_or(0)
        };
        let (child, of_type) = match ty {
            NthType::Child | NthType::OfType => (0, 0),
            NthType::LastChild | NthType::OnlyChild => (reach, 0),
            NthType::LastOfType | NthType::OnlyOfType => (0, reach),
        };
        Self { child, of_type }
    }

    pub(crate) fn max(self, other: Self) -> Self {
        Self {
            child: self.child.max(other.child),
            of_type: self.of_type.max(other.of_type),
        }
    }

    pub(crate) fn is_unbounded(self) -> bool {
        self.child.max(self.of_type) == u32::MAX
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct SelectorFeatures {
    /// A `:has()`. What it anchors can be anywhere around the change, so all of the page has to
    /// match again.
    pub(crate) has_relative: bool,
    /// A `+`, a `~` or an `:nth-child(… of …)`. Other structural pseudo-classes only depend on the
    /// list of children, which has its own way to restyle them.
    pub(crate) has_sibling: bool,
    /// An `:nth-child(… of …)`, which counts only some of the siblings.
    pub(crate) counts_some: bool,
    pub(crate) end: EndReach,
}

impl SelectorFeatures {
    /// Whether every flag is already set as far as it can go, so no rule can change them.
    fn is_saturated(&self) -> bool {
        self.has_relative && self.has_sibling && self.counts_some && self.end.is_unbounded()
    }
}

impl SelectorVisitor for SelectorFeatures {
    type Impl = SelectorImpl;

    fn visit_complex_selector(&mut self, combinator_to_right: Option<Combinator>) -> bool {
        self.has_sibling |= combinator_to_right.is_some_and(|combinator| combinator.is_sibling());
        !self.is_saturated()
    }

    fn visit_simple_selector(&mut self, component: &Component<SelectorImpl>) -> bool {
        self.has_relative |= matches!(component, Component::Has(_));
        let nth_of = matches!(component, Component::NthOf(_));
        self.counts_some |= nth_of;
        self.has_sibling |= nth_of;
        let end = match component {
            Component::Nth(data) => EndReach::of(data.ty, data.an_plus_b),
            // The siblings that count can be anywhere, with any number of others between them.
            // That makes the distance in all siblings say nothing.
            Component::NthOf(data) if data.nth_data().ty.is_from_end() => EndReach::UNBOUNDED,
            _ => EndReach::default(),
        };
        self.end = self.end.max(end);
        !self.is_saturated()
    }

    /// Only the positions matter in a `:has()`. Its combinators do not lead to the elements that
    /// the rule is for, and all of the page matches again for them anyway.
    fn visit_relative_selector_list(&mut self, list: &[RelativeSelector<SelectorImpl>]) -> bool {
        if self.is_saturated() {
            return false;
        }
        let mut inner = Self::default();
        for relative in list {
            relative.selector.visit(&mut inner);
        }
        self.end = self.end.max(inner.end);
        !self.is_saturated()
    }
}

impl SelectorFeatures {
    fn add(&mut self, selectors: &SelectorList<SelectorImpl>) {
        for selector in selectors.slice() {
            selector.visit(self);
            if self.is_saturated() {
                break;
            }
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
            if found.is_saturated() {
                break;
            }
        }
        found
    }
}

#[cfg(test)]
mod tests;
