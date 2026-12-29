// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::boxed::Box;

use crate::atom::Atom;
use crate::shape::PropertyFlags;
use crate::value::ShapeId;

pub(crate) const CLASS_DEF_IMPLICIT: u8 = 1 << 0;
pub(crate) const CLASS_DEF_CTOR_HOME: u8 = 1 << 1;
pub(crate) const CLASS_DEF_FIELDS_HOME: u8 = 1 << 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClassMemberKind {
    Method {
        child_idx: u16,
        needs_home: bool,
    },
    Getter {
        get_idx: u16,
        needs_home: bool,
    },
    AccessorPair {
        get_idx: u16,
        set_idx: u16,
        get_needs_home: bool,
        set_needs_home: bool,
    },
    ConstField {
        const_idx: u16,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ClassMember {
    pub(crate) atom: Atom,
    pub(crate) kind: ClassMemberKind,
}

#[derive(Clone, Debug)]
pub(crate) struct ClassDef {
    pub(crate) ctor_child: u16,
    pub(crate) ctor_length: u16,
    pub(crate) name_const: u16,
    pub(crate) fields_child: u16,
    pub(crate) flags: u8,
    pub(crate) proto_members: Box<[ClassMember]>,
    pub(crate) static_members: Box<[ClassMember]>,
    pub(crate) proto_shape: ShapeId,
    pub(crate) ctor_shape: ShapeId,
}

impl ClassDef {
    pub(crate) fn heap_bytes(&self) -> usize {
        core::mem::size_of_val(&*self.proto_members) + core::mem::size_of_val(&*self.static_members)
    }

    pub(crate) fn atoms(&self) -> impl Iterator<Item = Atom> + '_ {
        self.proto_members
            .iter()
            .chain(self.static_members.iter())
            .map(|member| member.atom)
    }
}

impl ClassMemberKind {
    pub(crate) fn property_flags(self) -> PropertyFlags {
        match self {
            Self::Method { .. } => PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE),
            Self::Getter { .. } => PropertyFlags::ACCESSOR.union(PropertyFlags::CONFIGURABLE),
            Self::AccessorPair { .. } => PropertyFlags::ACCESSOR
                .union(PropertyFlags::ACCESSOR_PAIR)
                .union(PropertyFlags::CONFIGURABLE),
            Self::ConstField { .. } => PropertyFlags::DEFAULT,
        }
    }
}
