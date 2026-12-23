// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Component state for the cross-realm cycle collector: which V8 handles are weak together,
//! and which proxy ids belong to a component.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};

use wasm_bindgen::JsValue;

use super::handles::{DEAD_COMP, HandleEntry, Shared, SharedRef};

thread_local! {
    static PENDING_PROXY_RELEASES: RefCell<Vec<(Weak<RefCell<Shared>>, u32)>> =
        const { RefCell::new(Vec::new()) };
}

pub(super) fn queue_pending_proxy_release(shared: &SharedRef, id: u32) {
    let ptr = Rc::as_ptr(shared) as usize;
    PENDING_PROXY_RELEASES.with(|cell| {
        let mut pending = cell.borrow_mut();
        let duplicate = pending
            .iter()
            .any(|(weak, held)| *held == id && weak.as_ptr() as usize == ptr);
        if !duplicate {
            pending.push((Rc::downgrade(shared), id));
        }
    });
}

pub(super) fn take_pending_proxy_releases(shared: &SharedRef) -> Vec<u32> {
    let ptr = Rc::as_ptr(shared) as usize;
    PENDING_PROXY_RELEASES.with(|cell| {
        let mut pending = cell.borrow_mut();
        let mut ids = Vec::new();
        pending.retain(|(weak, id)| {
            if weak.as_ptr() as usize == ptr {
                ids.push(*id);
                false
            } else {
                true
            }
        });
        ids
    })
}

/// Weak components of one realm. Interior mutable because handle reads run under a shared borrow.
pub(super) struct GrayState {
    members: RefCell<Vec<Vec<u32>>>,
    proxy_comp: RefCell<HashMap<u32, u32>>,
    any_weak: Cell<bool>,
}

impl GrayState {
    pub(super) fn new() -> Self {
        Self {
            members: RefCell::new(Vec::new()),
            proxy_comp: RefCell::new(HashMap::new()),
            any_weak: Cell::new(false),
        }
    }

    /// Returns whether any component still has members to strengthen.
    pub(super) fn any_weak(&self) -> bool {
        self.any_weak.get()
    }

    /// Returns the number of components in the current epoch.
    pub(super) fn component_count(&self) -> u32 {
        self.members.borrow().len() as u32
    }

    /// Creates an empty component and returns its id.
    pub(super) fn add_component(&self) -> u32 {
        let mut members = self.members.borrow_mut();
        members.push(Vec::new());
        (members.len() - 1) as u32
    }

    /// Adds a weak handle to its component.
    pub(super) fn add_member(&self, comp: u32, raw: u32) {
        if let Some(list) = self.members.borrow_mut().get_mut(comp as usize) {
            list.push(raw);
            self.any_weak.set(true);
        }
    }

    /// Empties and returns the members of a component.
    pub(super) fn take_members(&self, comp: u32) -> Vec<u32> {
        let mut members = self.members.borrow_mut();
        match members.get_mut(comp as usize) {
            Some(list) => std::mem::take(list),
            None => Vec::new(),
        }
    }

    /// Recomputes the fast weak flag after a component is strengthened.
    pub(super) fn refresh_any_weak(&self) {
        let any = self.members.borrow().iter().any(|list| !list.is_empty());
        self.any_weak.set(any);
    }

    /// Maps a live proxy id to its component.
    pub(super) fn set_proxy_comp(&self, id: u32, comp: u32) {
        self.proxy_comp.borrow_mut().insert(id, comp);
    }

    /// Returns the component of a proxy id, if any.
    pub(super) fn proxy_comp(&self, id: u32) -> Option<u32> {
        self.proxy_comp.borrow().get(&id).copied()
    }

    /// Forgets a released proxy id.
    pub(super) fn remove_proxy(&self, id: u32) {
        self.proxy_comp.borrow_mut().remove(&id);
    }

    /// Drops all previous epoch components and proxy links.
    pub(super) fn clear(&self) {
        self.members.borrow_mut().clear();
        self.proxy_comp.borrow_mut().clear();
        self.any_weak.set(false);
    }
}

impl Shared {
    pub(super) fn touch_existing(&self, raw: u32) -> bool {
        let Some(entry) = self.entries.get(raw as usize).and_then(Option::as_ref) else {
            return false;
        };
        self.touch_entry(entry)
    }

    pub(super) fn touch_entry(&self, entry: &HandleEntry) -> bool {
        let Some(comp) = entry.weak_comp() else {
            return true;
        };
        if comp != DEAD_COMP {
            self.strengthen(comp);
        }
        if entry.is_weak() {
            super::cc::record_dead_read();
            return false;
        }
        true
    }

    /// Strengthens one component before Wind uses any of its handles.
    pub(crate) fn strengthen(&self, comp: u32) {
        let members = self.gray.take_members(comp);
        if members.is_empty() {
            return;
        }
        for raw in members {
            if let Some(entry) = self.entries.get(raw as usize).and_then(Option::as_ref) {
                entry.strengthen(comp);
            }
            if let Some(receiver) = self.method_receivers.get(&raw) {
                receiver.strengthen(comp);
            }
        }
        self.gray.refresh_any_weak();
        super::cc::record_revocation();
    }

    /// Strengthens every component before an epoch reads the handles.
    pub(super) fn revoke_all(&self) {
        let count = self.gray.component_count();
        for comp in 0..count {
            self.strengthen(comp);
        }
        self.gray.clear();
    }

    /// Returns the strong values of a handle for the keeper graph (no touch).
    pub(super) fn strong_handle_values(&self, raw: u32) -> Vec<JsValue> {
        let Some(entry) = self.entries.get(raw as usize).and_then(Option::as_ref) else {
            return Vec::new();
        };
        let Some(value) = entry.strong_value() else {
            return Vec::new();
        };
        if !value.is_object() && !value.is_function() {
            return Vec::new();
        }
        let mut values = vec![value];
        if let Some(receiver) = self.method_receivers.get(&raw) {
            if let Some(receiver) = receiver.strong_value() {
                if receiver.is_object() || receiver.is_function() {
                    values.push(receiver);
                }
            }
        }
        values
    }

    /// Demotes one handle and its method receiver into a component.
    pub(super) fn demote_handle(&self, raw: u32, comp: u32) -> u64 {
        if raw == self.global_handle {
            return 0;
        }
        let mut demoted = 0;
        if let Some(entry) = self.entries.get(raw as usize).and_then(Option::as_ref) {
            if entry.demote(comp) {
                demoted += 1;
            }
        }
        if let Some(receiver) = self.method_receivers.get(&raw) {
            if receiver.demote(comp) {
                demoted += 1;
            }
        }
        if demoted > 0 {
            self.gray.add_member(comp, raw);
        }
        demoted
    }

    /// Counts weak entries and weak entries whose target is already gone.
    pub(super) fn weak_counts(&self) -> (u64, u64) {
        let mut live = 0u64;
        let mut dead = 0u64;
        for entry in self
            .entries
            .iter()
            .flatten()
            .chain(self.method_receivers.values())
        {
            if let Some(is_dead) = entry.weak_mark() {
                if is_dead {
                    dead += 1;
                } else {
                    live += 1;
                }
            }
        }
        (live, dead)
    }

    pub(super) fn has_live_handle(&self, raw: u32) -> bool {
        let Some(entry) = self.entries.get(raw as usize).and_then(Option::as_ref) else {
            return false;
        };
        self.touch_entry(entry)
    }

    pub(super) fn has_method_receiver(&self, raw: u32) -> bool {
        let Some(entry) = self.method_receivers.get(&raw) else {
            return false;
        };
        self.touch_entry(entry)
    }

    pub(super) fn method_receiver(&self, raw: u32) -> Option<JsValue> {
        let entry = self.method_receivers.get(&raw)?;
        if !self.touch_entry(entry) {
            return None;
        }
        entry.strong_value()
    }

    pub(super) fn touch_proxy(&self, id: u32) {
        if let Some(comp) = self.gray.proxy_comp(id) {
            self.strengthen(comp);
        }
    }
}
