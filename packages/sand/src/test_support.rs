// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shared test DomView wrapper that counts every call into a TestDom.

use std::cell::Cell;

use crate::dom::{DomView, ElementState, NamespaceId, NodeId, TestDom};

thread_local! {
    static WORK: Cell<usize> = const { Cell::new(0) };
    static WORK_LIMIT: Cell<Option<usize>> = const { Cell::new(None) };
}

pub(crate) fn bump_work(units: usize) {
    let next = WORK.with(|cell| cell.get().saturating_add(units));
    WORK.with(|cell| cell.set(next));
    if WORK_LIMIT.with(Cell::get).is_some_and(|limit| next > limit) {
        panic!("work limit exceeded at {next}");
    }
}

pub(crate) fn reset_work() {
    WORK.with(|cell| cell.set(0));
}

pub(crate) fn work() -> usize {
    WORK.with(|cell| cell.get())
}

pub(crate) fn with_work_limit<T>(limit: usize, run: impl FnOnce() -> T) -> T {
    let previous = WORK_LIMIT.with(|cell| cell.replace(Some(limit)));
    struct Reset(Option<usize>);
    impl Drop for Reset {
        fn drop(&mut self) {
            WORK_LIMIT.with(|cell| cell.set(self.0));
        }
    }
    let _reset = Reset(previous);
    run()
}

pub(crate) struct CountingDom<'a> {
    pub(crate) dom: &'a TestDom,
    pub(crate) shadow_child: Option<(NodeId, NodeId)>,
    pub(crate) has_shadow_roots: bool,
    pub(crate) shadow_host_all: bool,
    pub(crate) calls: Cell<usize>,
}

impl<'a> CountingDom<'a> {
    pub(crate) fn new(dom: &'a TestDom) -> Self {
        Self {
            dom,
            shadow_child: None,
            has_shadow_roots: false,
            shadow_host_all: false,
            calls: Cell::new(0),
        }
    }
    fn count(&self) {
        self.calls.set(self.calls.get() + 1);
    }
}

macro_rules! forward_counted {
    ($($m:ident($($a:ident: $t:ty),*) -> $r:ty;)*) => {
        $(fn $m(&self, $($a: $t),*) -> $r { self.count(); self.dom.$m($($a),*) })*
    };
}

impl DomView for CountingDom<'_> {
    fn parent(&self, n: NodeId) -> Option<NodeId> {
        self.count();
        if self.shadow_child.is_some_and(|(child, _)| child == n) {
            None
        } else {
            self.dom.parent(n)
        }
    }
    fn flat_parent(&self, n: NodeId) -> Option<NodeId> {
        match self.shadow_child {
            Some((child, host)) if child == n => Some(host),
            _ => self.dom.parent(n),
        }
    }
    fn has_shadow_roots(&self) -> bool {
        self.has_shadow_roots
    }
    fn shadow_host(&self, n: NodeId) -> Option<NodeId> {
        (self.shadow_host_all && self.dom.is_element(n)).then_some(n)
    }
    forward_counted! {
        node_count() -> usize; root() -> NodeId;
        first_child(n: NodeId) -> Option<NodeId>; last_child(n: NodeId) -> Option<NodeId>;
        prev_sibling(n: NodeId) -> Option<NodeId>; next_sibling(n: NodeId) -> Option<NodeId>;
        is_element(n: NodeId) -> bool; is_text(n: NodeId) -> bool;
        is_empty_for_pseudo(n: NodeId) -> bool; tag_name(n: NodeId) -> Option<&str>;
        namespace(n: NodeId) -> NamespaceId; id_str(n: NodeId) -> Option<&str>;
        has_class(n: NodeId, c: &str, ci: bool) -> bool;
        for_each_class(n: NodeId, f: &mut dyn FnMut(&str)) -> ();
        attr_value(n: NodeId, a: &str) -> Option<&str>;
        element_state(n: NodeId) -> ElementState; inline_style(n: NodeId) -> Option<&str>;
        has_part(n: NodeId, p: &str) -> bool;
    }
}
