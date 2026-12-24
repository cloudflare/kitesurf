// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Block flow in one walk over the DOM, in document order and from computed styles. It builds no
//! boxes and no fragments, can stop between two blocks, and goes on later with the same result.
//! Nothing in the product uses it yet: `probe` compares it with the engine that does the layout.

mod child_edit;
mod content;
mod dirty;
mod flex;
mod flex_intrinsic;
mod flat;
mod floats;
mod flow;
pub(crate) mod generated;
mod grid;
mod intrinsic;
mod island;
mod kept;
mod lines;
mod place_positioned;
mod positioned;
mod probe;
mod product;
pub(crate) mod read;
mod read_ink;
pub(crate) mod read_lines;
pub(crate) mod read_transform;
pub(crate) mod read_scroll;
mod record;
mod replaced;
pub mod reuse_probe;
mod shift;
mod splice;
mod split_inline;
pub use walk::nested::skip::Since;
mod styles;
mod table;
mod update;
mod verify;
pub(crate) mod walk;
mod width_store;

pub use floats::{Band, Floats, MarginBox};
pub use probe::SweepProbe;
pub(crate) use probe::trim_record_widths;
pub(crate) use product::RecordLayout;
