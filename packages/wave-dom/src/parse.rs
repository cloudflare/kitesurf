// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! HTML5 and XML parsing into a [`Document`].

mod entry;
mod selectedcontent;
mod shadow;
mod sink;
mod stream;
mod stylo;
mod tokenizer;

pub use entry::{
    ParseMode, ParseOptions, parse_fragment, parse_fragment_into, parse_html,
    parse_html_owned_deferred, parse_html_parts_deferred, parse_with_options, parse_xml,
};
pub(crate) use selectedcontent::{subtree_contains_selectedcontent, sync_selectedcontent};
pub use sink::{DocRestore, ParseEvent, WaveHandle, WaveTreeSink};
pub use stream::{ParseStream, ScriptKind, ScriptPause};
pub use tokenizer::{CoreTokenHandler, SharedSink, SharedTokenizer, shared_tokenizer};

#[cfg(test)]
mod stream_tests;

#[cfg(test)]
mod tests;
