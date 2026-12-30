// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! SVG view-fragment (`image.svg#view`) and sprite `:target` rewriting lived in
//! the removed Blitz backend; the wave SVG snapshot path parses each subtree
//! with usvg and has no equivalent hook to test.

#![cfg(test)]
