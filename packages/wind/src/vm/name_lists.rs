// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Lists of names that loops over objects of one shape share. Such objects have the same names in
//! the same order, so nothing has to be found out again while no prototype changes.

use crate::value::{ObjectId, ShapeId};

const INDEX_BITS: u32 = 6;
const LISTS: usize = 1 << INDEX_BITS;

#[derive(Clone, Copy)]
struct Entry {
    shape: ShapeId,
    proto: Option<ObjectId>,
    epoch: u32,
    list: Option<ObjectId>,
}

impl Entry {
    const EMPTY: Self = Self {
        shape: ShapeId::DICT,
        proto: None,
        epoch: 0,
        list: None,
    };
}

/// This does not keep a list alive. A collection that frees one, young or full, also starts a new
/// prototype epoch. So whatever is found here is still there, with all of its names.
#[derive(Clone)]
pub(crate) struct NameLists(Box<[Entry; LISTS]>);

impl NameLists {
    pub(crate) fn new() -> Self {
        Self(Box::new([Entry::EMPTY; LISTS]))
    }

    fn slot(shape: ShapeId, proto: Option<ObjectId>) -> usize {
        let proto = proto.map_or(0, ObjectId::raw);
        let mixed = (shape.0 ^ proto.rotate_left(16)).wrapping_mul(0x9E37_79B1);
        (mixed >> (u32::BITS - INDEX_BITS)) as usize
    }

    pub(crate) fn find(
        &self,
        shape: ShapeId,
        proto: Option<ObjectId>,
        epoch: u32,
    ) -> Option<ObjectId> {
        let entry = self.0[Self::slot(shape, proto)];
        let same = entry.shape == shape && entry.proto == proto && entry.epoch == epoch;
        entry.list.filter(|_| same)
    }

    pub(crate) fn insert(
        &mut self,
        shape: ShapeId,
        proto: Option<ObjectId>,
        epoch: u32,
        list: ObjectId,
    ) {
        self.0[Self::slot(shape, proto)] = Entry {
            shape,
            proto,
            epoch,
            list: Some(list),
        };
    }
}
