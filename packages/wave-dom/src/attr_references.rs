// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The attributes that style sheets read with `attr()`.

use markup5ever::LocalName;
use rustc_hash::FxHashSet;

/// The most names kept; past this any attribute may be read, so every change rebuilds.
const MAX_ATTR_NAMES: usize = 256;

/// Attribute names found in `attr()`, so that changing any other attribute keeps the boxes.
/// Names are never removed: a sheet that is gone only costs an extra rebuild.
#[derive(Clone, Debug, Default)]
pub struct AttrReferences {
    /// Lower case, as HTML attribute names are compared.
    names: FxHashSet<Box<str>>,
    /// Some reference is not a plain name, so it may read any attribute.
    any: bool,
}

impl AttrReferences {
    /// Find the references in the text of a style sheet. Comments and strings are not skipped,
    /// so this can find too many, never too few.
    #[cfg(test)]
    pub(crate) fn in_css(css: &str) -> Self {
        crate::css_compat::SheetScan::of(css).attr_references
    }

    /// Add the name at the start of `arguments`, the text after `attr(`.
    pub(crate) fn add(&mut self, arguments: &str) {
        if self.any {
            return;
        }
        let arguments = arguments.trim_start();
        // A placeholder such as `attr(<name>)` names no attribute.
        if arguments.starts_with('<') {
            return;
        }
        let is_name =
            |ch: char| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') || !ch.is_ascii();
        let (name, rest) = match arguments.as_bytes().first().copied() {
            Some(quote @ (b'"' | b'\'')) => {
                let Some(end) = arguments[1..].find(char::from(quote)).map(|end| end + 1) else {
                    self.any = true;
                    return;
                };
                let name = &arguments[1..end];
                if name.is_empty() || !name.chars().all(is_name) {
                    self.any = true;
                    return;
                }
                (name, &arguments[end + 1..])
            }
            _ => {
                let end = arguments.find(|ch| !is_name(ch)).unwrap_or(arguments.len());
                (&arguments[..end], &arguments[end..])
            }
        };
        // An escape, a namespace, a comment or a function such as `var()` follows no plain name.
        let is_plain = rest
            .as_bytes()
            .first()
            .copied()
            .is_none_or(|byte| byte.is_ascii_whitespace() || matches!(byte, b')' | b','));
        if name.is_empty() || !is_plain {
            self.any = true;
            return;
        }
        if self.names.len() >= MAX_ATTR_NAMES {
            self.any = true;
            self.names.clear();
            return;
        }
        self.names
            .insert(name.to_ascii_lowercase().into_boxed_str());
    }

    pub(crate) fn extend(&mut self, other: Self) {
        self.any |= other.any;
        if self.any {
            return;
        }
        self.names.extend(other.names);
    }

    pub(crate) fn is_empty(&self) -> bool {
        !self.any && self.names.is_empty()
    }

    pub(crate) fn may_name(&self, attr: &LocalName) -> bool {
        if self.any || self.names.contains(&**attr) {
            return true;
        }
        self.names.contains(attr.to_ascii_lowercase().as_str())
    }
}

#[cfg(test)]
mod tests;
