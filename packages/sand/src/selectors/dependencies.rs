// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![forbid(unsafe_code)]

use super::{AttrSelector, Combinator, CompiledSelector, NamespaceMatch, PseudoClass, SelectorOp};
use crate::dom::ElementState;

/// One thing a selector op reads from the document. Every `SelectorOp` and
/// `PseudoClass` maps to its dependencies here, so a new variant cannot be
/// silently skipped by a walk that decides what a selector depends on.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Dependency<'a> {
    Class(&'a str),
    Id(&'a str),
    Tag(&'a str, NamespaceMatch),
    Attr(&'a AttrSelector),
    /// `:lang()` reads the inherited `lang` attribute.
    Lang,
    /// `:dir()` reads `dir`, `value` and `type`.
    Dir,
    /// `::part()` reads the `part` attribute.
    Part,
    State(ElementState),
    /// Position among siblings (`:first-child`, `:nth-child()`, of-type variants).
    SiblingPosition,
    Empty,
    Root,
    /// Descendants of the anchor, as read by a relative `:has()` selector.
    Descendants,
    /// Ancestors (`Child`/`Descendant`) or preceding siblings (`NextSibling`/`SubsequentSibling`).
    Combinator(Combinator),
    Scope,
    ShadowHost,
    /// Nested selector list; callers descend it and visit shared `:is()` lists once.
    Nested(&'a [CompiledSelector]),
}

/// Reports every dependency of one op, without descending nested selector lists.
pub(crate) fn visit_op_dependencies<'a>(
    op: &'a SelectorOp,
    visit: &mut impl FnMut(Dependency<'a>),
) {
    match op {
        SelectorOp::Universal => {}
        SelectorOp::Tag { name, ns } => visit(Dependency::Tag(name, *ns)),
        SelectorOp::Id(id) => visit(Dependency::Id(id)),
        SelectorOp::Class(class) => visit(Dependency::Class(class)),
        SelectorOp::Attr(attr) => visit(Dependency::Attr(attr)),
        SelectorOp::Part(_) => visit(Dependency::Part),
        SelectorOp::Is(list) => visit(Dependency::Nested(list)),
        SelectorOp::Not(list) => visit(Dependency::Nested(list)),
        SelectorOp::Has(list) => {
            visit(Dependency::Nested(list));
            visit(Dependency::Descendants);
        }
        SelectorOp::Anchor => visit(Dependency::Scope),
        SelectorOp::Combinator(comb) => visit(Dependency::Combinator(*comb)),
        SelectorOp::Pseudo(pseudo) => match pseudo {
            PseudoClass::Root => visit(Dependency::Root),
            PseudoClass::Empty => visit(Dependency::Empty),
            PseudoClass::FirstChild
            | PseudoClass::LastChild
            | PseudoClass::OnlyChild
            | PseudoClass::FirstOfType
            | PseudoClass::LastOfType
            | PseudoClass::OnlyOfType => visit(Dependency::SiblingPosition),
            PseudoClass::Scope => visit(Dependency::Scope),
            PseudoClass::Host(list) => {
                visit(Dependency::ShadowHost);
                if let Some(list) = list {
                    visit(Dependency::Nested(list.as_slice()));
                }
            }
            PseudoClass::HostContext(list) => {
                visit(Dependency::ShadowHost);
                visit(Dependency::Nested(list.as_slice()));
            }
            PseudoClass::State(state) => visit(Dependency::State(*state)),
            PseudoClass::AnyLink => visit(Dependency::State(
                ElementState::LINK.union(ElementState::VISITED),
            )),
            PseudoClass::Lang(_) => visit(Dependency::Lang),
            PseudoClass::Dir(_) => visit(Dependency::Dir),
            PseudoClass::Nth(nth) => {
                visit(Dependency::SiblingPosition);
                if let Some(of) = &nth.of {
                    visit(Dependency::Nested(of.as_slice()));
                }
            }
        },
    }
}
