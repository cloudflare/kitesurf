// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Plain-data checks the direct JSON serializer runs while it writes.

use rustc_hash::FxHashSet;
use super::{is_boxed_wrapper, is_raw_json};
use crate::atom::Atom;
use crate::builtins::json_codec::needs_lookup;
use crate::heap::{Heap, ObjHeader, ObjectKind};
use crate::value::{ObjectId, ShapeId};

fn is_exotic(header: &ObjHeader) -> bool {
    matches!(header.kind, ObjectKind::Proxy | ObjectKind::Host) || header.shape == ShapeId::PROXY
}

pub(crate) fn plain_object(header: &ObjHeader) -> bool {
    !is_exotic(header) && !is_raw_json(header) && !is_boxed_wrapper(header) && !needs_lookup(header)
}

pub(crate) fn has_own(heap: &Heap, header: &ObjHeader, atom: Atom) -> bool {
    if header.shape == ShapeId::DICT {
        return heap
            .dicts
            .get_raw(header.aux)
            .is_some_and(|dict| dict.contains_key(atom));
    }
    heap.shapes.lookup(header.shape, atom).is_some()
}

pub(crate) fn plain_proto(
    heap: &Heap,
    proto: Option<ObjectId>,
    cache: &mut FxHashSet<ObjectId>,
) -> bool {
    let Some(first) = proto else {
        return true;
    };
    if cache.contains(&first) {
        return true;
    }
    let mut current = proto;
    while let Some(id) = current {
        let header = heap.header(id);
        if is_exotic(&header) || has_own(heap, &header, Atom::TO_JSON) {
            return false;
        }
        current = header.proto;
    }
    cache.insert(first);
    true
}
