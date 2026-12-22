// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Stored functions: the bytecode of a classic script that was seen before. A background job
//! writes one file for it, and a page then runs the script without parsing it. Each function is a
//! stub until its first call copies it out of the file.

mod format;
mod write;
#[cfg(test)]
mod tests;

pub use format::{BUILD, Source, SourceHash};
pub use write::{WriteOptions, write};
