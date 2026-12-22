// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Index of element ids and anchor names: the hash of a name to the nodes that carry it.

use std::mem::size_of;

use rustc_hash::FxHashMap;

use crate::text_buf::hash_str;
use crate::NodeId;

/// A slot holds a node id, which is non-zero, so the option is no wider than the id.
const _: () = assert!(size_of::<Option<NodeId>>() == 4);

/// The slot count a new table starts with.
const INITIAL_SLOTS: usize = 8;

/// The nodes that carry one id or one anchor name, found by a hash of the name. The name is read
/// back from the node's attribute for equality, so the index keeps no copy of it. The first node
/// of a name takes a 4-byte slot; a name that several nodes share lists the others at the side.
#[derive(Default)]
pub(crate) struct FragmentIndex {
    slots: Vec<Option<NodeId>>,
    used: usize,
    shared: FxHashMap<u32, Vec<NodeId>>,
}

impl FragmentIndex {
    /// Call `visit` for every node that carries `name`, which `name_of` reads from a node.
    pub(crate) fn for_each<'a>(
        &self,
        name: &str,
        name_of: &impl Fn(NodeId) -> Option<&'a str>,
        mut visit: impl FnMut(NodeId),
    ) {
        if self.slots.is_empty() {
            return;
        }
        let hash = hash_str(name);
        if let Ok(slot) = self.probe(hash, name, name_of) {
            if let Some(node) = self.slots[slot] {
                visit(node);
            }
        }
        let Some(nodes) = self.shared.get(&shared_key(hash)) else {
            return;
        };
        for &node in nodes {
            if name_of(node) == Some(name) {
                visit(node);
            }
        }
    }

    /// How many nodes carry `name`.
    pub(crate) fn count<'a>(
        &self,
        name: &str,
        name_of: &impl Fn(NodeId) -> Option<&'a str>,
    ) -> usize {
        let mut count = 0;
        self.for_each(name, name_of, |_| count += 1);
        count
    }

    /// Add `node` as a carrier of `name`, whose attribute must already hold it.
    pub(crate) fn insert<'a>(
        &mut self,
        name: &str,
        node: NodeId,
        name_of: &impl Fn(NodeId) -> Option<&'a str>,
    ) {
        let hash = hash_str(name);
        if self.slots.is_empty() || (self.used + 1) * 4 > self.slots.len() * 3 {
            self.grow(name_of);
        }
        match self.probe(hash, name, name_of) {
            Err(slot) => {
                self.slots[slot] = Some(node);
                self.used += 1;
            }
            Ok(slot) if self.slots[slot] == Some(node) => {}
            Ok(_) => {
                let nodes = self.shared.entry(shared_key(hash)).or_default();
                if !nodes.contains(&node) {
                    nodes.push(node);
                }
            }
        }
    }

    /// Remove `node` as a carrier of `name`. The node's attribute already holds its new value or
    /// none, so the caller passes the name it had before.
    pub(crate) fn remove<'a>(
        &mut self,
        name: &str,
        node: NodeId,
        name_of: &impl Fn(NodeId) -> Option<&'a str>,
    ) {
        if self.slots.is_empty() {
            return;
        }
        let hash = hash_str(name);
        let key = shared_key(hash);
        if remove_shared(&mut self.shared, key, node) {
            return;
        }
        let Some(slot) = self.slot_of(hash, node) else {
            return;
        };
        let mut promoted = None;
        let mut empty = false;
        if let Some(nodes) = self.shared.get_mut(&key) {
            if let Some(position) = nodes.iter().position(|&entry| name_of(entry) == Some(name)) {
                promoted = Some(nodes.swap_remove(position));
            }
            empty = nodes.is_empty();
        }
        if empty {
            self.shared.remove(&key);
        }
        match promoted {
            Some(next) => self.slots[slot] = Some(next),
            None => self.delete_slot(slot, name_of),
        }
    }

    /// The slot that holds a node carrying `name`, or the first empty slot of its probe path.
    fn probe<'a>(
        &self,
        hash: u64,
        name: &str,
        name_of: &impl Fn(NodeId) -> Option<&'a str>,
    ) -> Result<usize, usize> {
        let mask = self.slots.len() - 1;
        let mut slot = (hash as usize) & mask;
        for _ in 0..self.slots.len() {
            match self.slots[slot] {
                None => return Err(slot),
                Some(node) if name_of(node) == Some(name) => return Ok(slot),
                Some(_) => slot = (slot + 1) & mask,
            }
        }
        Err(slot)
    }

    /// The slot that holds `node`, probed from `hash`. The node's attribute no longer holds the
    /// name, so only its id can be matched.
    fn slot_of(&self, hash: u64, node: NodeId) -> Option<usize> {
        let mask = self.slots.len() - 1;
        let mut slot = (hash as usize) & mask;
        for _ in 0..self.slots.len() {
            match self.slots[slot] {
                None => return None,
                Some(entry) if entry == node => return Some(slot),
                Some(_) => slot = (slot + 1) & mask,
            }
        }
        None
    }

    /// Double the slots and place every node again by the hash of the name it carries.
    fn grow<'a>(&mut self, name_of: &impl Fn(NodeId) -> Option<&'a str>) {
        let capacity = if self.slots.is_empty() {
            INITIAL_SLOTS
        } else {
            self.slots.len() * 2
        };
        let old = std::mem::replace(&mut self.slots, vec![None; capacity]);
        self.used = 0;
        for node in old.into_iter().flatten() {
            let hash = name_of(node).map_or(0, hash_str);
            let mask = self.slots.len() - 1;
            let mut slot = (hash as usize) & mask;
            while self.slots[slot].is_some() {
                slot = (slot + 1) & mask;
            }
            self.slots[slot] = Some(node);
            self.used += 1;
        }
    }

    /// Clear the slot at `hole` and shift back the later nodes whose probe path crosses it.
    fn delete_slot<'a>(&mut self, mut hole: usize, name_of: &impl Fn(NodeId) -> Option<&'a str>) {
        let mask = self.slots.len() - 1;
        self.used -= 1;
        let mut scan = hole;
        loop {
            scan = (scan + 1) & mask;
            let Some(node) = self.slots[scan] else {
                break;
            };
            let home = (name_of(node).map_or(0, hash_str) as usize) & mask;
            let to_hole = hole.wrapping_sub(home) & mask;
            let to_scan = scan.wrapping_sub(home) & mask;
            let crosses = to_hole < to_scan;
            if crosses {
                self.slots[hole] = Some(node);
                hole = scan;
            }
        }
        self.slots[hole] = None;
    }
}

/// The low half of a name hash, which keys the side list.
fn shared_key(hash: u64) -> u32 {
    (hash >> 32) as u32
}

/// Drop `node` from the side list of `key`, and drop the list when it empties.
fn remove_shared(shared: &mut FxHashMap<u32, Vec<NodeId>>, key: u32, node: NodeId) -> bool {
    let Some(nodes) = shared.get_mut(&key) else {
        return false;
    };
    let Some(position) = nodes.iter().position(|&entry| entry == node) else {
        return false;
    };
    nodes.swap_remove(position);
    let empty = nodes.is_empty();
    if empty {
        shared.remove(&key);
    }
    true
}
