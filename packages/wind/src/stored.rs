// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Stored functions: the bytecode of a script or a module that was seen before. A background job
//! writes one file for it, and a page then runs it without parsing. Each function is a
//! stub until its first call copies it out of the file.

mod carrier;
mod format;
mod load;
#[doc(hidden)]
pub mod measure;
mod module;
mod write;
#[cfg(test)]
mod tests;

pub use carrier::{StoredFile, Take};
pub use format::{BUILD, Source, SourceHash};
pub use load::{Refused, StoredCounts};
pub use module::StoredModule;
pub use write::{WriteOptions, write};

pub(crate) use module::{link_module, module_bindings, round_trip_module};
pub(crate) use load::{StoredScripts, ensure_loaded, is_stub, load_function, round_trip};
