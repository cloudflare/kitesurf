// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Stored functions: the bytecode of a classic script that was seen before. A background job
//! writes one file for it, and a page then runs the script without parsing it. Each function is a
//! stub until its first call copies it out of the file.

mod carrier;
mod format;
mod load;
#[doc(hidden)]
pub mod measure;
mod write;
#[cfg(test)]
mod tests;

pub use carrier::{StoredFile, Take};
pub use format::{BUILD, Source, SourceHash};
pub use load::{Refused, StoredCounts};
pub use write::{WriteOptions, write};

pub(crate) use load::{
    StoredScripts, ensure_loaded, is_stub, load_function, position_of, raised, round_trip,
};
