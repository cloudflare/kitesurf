// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Kitesurf-native pure-Rust ECMAScript engine.

pub mod atom;
pub mod builtins;
pub mod compiler;
pub mod error;
pub mod gc;
pub mod heap;
pub mod host;
pub mod module;
pub mod parser;
pub mod shape;
pub mod string;
pub mod value;
pub mod vm;

pub use atom::{Atom, AtomTable};
pub use error::{ErrorKind, JsError, Span};
pub use gc::{collect, GcStats, GrayGraphSnapshot, RootScope, RootStack};
pub use heap::{
    Arena, ElementsArena, ElementsKind, Heap, ObjHeader, ObjectKind, SlabClass, SparseElements,
};
pub use host::{CodeStore, HostHandle, HostHooks, NoopHostHooks, PropDesc, RejectionOp};
pub use shape::{DictEntry, DictObject, PropSlot, PropertyFlags, Shape, ShapeTable};
pub use string::{JsStringData, StringArena, StringKind};
pub use value::{
    BigIntId, ChunkId, DictId, ElementsId, ObjectId, OverflowId, ShapeId, StringId, SymbolId,
    UpvalId, Value,
};
