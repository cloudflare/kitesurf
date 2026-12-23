// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Block flow in one walk over the DOM, in document order and from computed styles. It builds no
//! boxes and no fragments, can stop between two blocks, and goes on later with the same result.
//! Nothing in the product uses it yet: `probe` compares it with the engine that does the layout.

mod content;
mod dirty;
mod flex;
mod flex_intrinsic;
mod flex_probe;
mod flat;
mod floats;
mod floats_probe;
mod flow;
pub(crate) mod generated;
mod generated_probe;
mod grid;
mod grid_probe;
mod intrinsic;
mod intrinsic_probe;
mod freeze;
pub mod freeze_probe;
mod island;
mod kept;
mod lines;
mod lines_probe;
mod place_positioned;
mod positioned;
mod positioned_probe;
mod probe;
mod product;
pub(crate) mod read;
mod read_ink;
pub(crate) mod read_lines;
pub(crate) mod read_ink;
mod read_probe;
pub(crate) mod read_transform;
mod read_transform_probe;
pub(crate) mod read_scroll;
mod read_scroll_probe;
mod record;
mod replaced;
mod replaced_probe;
pub mod reuse_probe;
mod shift;
mod splice;
pub use walk::nested::skip::Since;
mod styles;
mod table;
mod table_probe;
mod update;
mod verify;
mod walk;
mod width_store;
pub(crate) mod walk;

pub use flex_probe::flex_probe;
pub use generated_probe::GeneratedProbe;
pub use grid_probe::grid_report;
pub use intrinsic_probe::IntrinsicProbe;
pub use lines_probe::LinesProbe;
pub use positioned_probe::positioned_probe;
pub use floats::{Band, Floats, MarginBox};
pub use floats_probe::FloatsProbe;
pub use probe::SweepProbe;
pub(crate) use product::RecordLayout;
pub use read_probe::ReadProbe;
pub use read_transform_probe::ReadTransformProbe;
pub use read_scroll_probe::ReadScrollProbe;
pub use replaced_probe::replaced_probe;
pub use table_probe::TableProbe;
