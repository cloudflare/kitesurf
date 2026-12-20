// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Compact element storage and attribute helpers.

use std::cell::Cell;
use std::mem::size_of;

use markup5ever::{local_name, ns, LocalName, Namespace, Prefix};
use selectors::matching::ElementSelectorFlags;
use servo_arc::Arc;
use smallvec::SmallVec;
use style::data::ElementDataWrapper;
use style::properties::PropertyDeclarationBlock;
use style::shared_lock::Locked;
use stylo_atoms::Atom;
use stylo_dom::ElementState;

use crate::text_buf::{InternedStr, StringInterner};
use crate::NodeId;

const _: () = assert!(size_of::<NamespaceId>() == 1);

/// Compact element and attribute namespace identifier.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[repr(u8)]
pub enum NamespaceId {
    Html = 0,
    Svg = 1,
    MathMl = 2,
    XLink = 3,
    Xml = 4,
    Xmlns = 5,
    None = 6,
}

impl NamespaceId {
    /// Map a `markup5ever` namespace atom to its compact id.
    pub fn from_markup5ever(namespace: &Namespace) -> Self {
        if *namespace == ns!(html) {
            return Self::Html;
        }
        if *namespace == ns!(svg) {
            return Self::Svg;
        }
        if *namespace == ns!(mathml) {
            return Self::MathMl;
        }
        if *namespace == ns!(xlink) {
            return Self::XLink;
        }
        if *namespace == ns!(xml) {
            return Self::Xml;
        }
        if *namespace == ns!(xmlns) {
            return Self::Xmlns;
        }
        Self::None
    }

    /// Convert this id back to a `markup5ever` namespace atom.
    pub fn to_markup5ever(self) -> Namespace {
        match self {
            Self::Html => ns!(html),
            Self::Svg => ns!(svg),
            Self::MathMl => ns!(mathml),
            Self::XLink => ns!(xlink),
            Self::Xml => ns!(xml),
            Self::Xmlns => ns!(xmlns),
            Self::None => ns!(),
        }
    }

    /// Whether this is the HTML namespace.
    pub const fn is_html(self) -> bool {
        matches!(self, Self::Html)
    }

    /// Whether this is the SVG namespace.
    pub const fn is_svg(self) -> bool {
        matches!(self, Self::Svg)
    }
}

/// Attribute name parts shared by lookup keys.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct AttrName {
    pub local: LocalName,
    pub ns: NamespaceId,
    pub prefix: Option<Prefix>,
}

impl AttrName {
    /// Build an attribute name from its parts.
    pub fn new(local: LocalName, ns: NamespaceId, prefix: Option<Prefix>) -> Self {
        Self { local, ns, prefix }
    }
}

/// Stored attribute entry whose value lives in the document interner.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AttrEntry {
    pub local: LocalName,
    pub ns: NamespaceId,
    pub prefix: Option<Prefix>,
    pub value: InternedStr,
}

/// Image resource state kept for replaced elements.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ImageResourceState {
    pub src: String,
    pub natural_width: u32,
    pub natural_height: u32,
    pub loaded: bool,
    pub dims_only: bool,
    pub request_id: u32,
}

/// Cached SVG snapshot and intrinsic dimensions.
#[derive(Clone, Debug, Default)]
pub struct SvgSnapshot {
    pub tree: Option<usvg::Tree>,
    pub natural_width: Option<f32>,
    pub natural_height: Option<f32>,
    pub aspect_ratio: Option<f32>,
    pub source_hash: u64,
}

/// Form control state kept for replaced form elements.
#[derive(Clone, Debug, PartialEq)]
pub enum FormControlState {
    TextInput {
        value: String,
        placeholder: String,
        size: u32,
        is_password: bool,
    },
    TextArea {
        value: String,
        placeholder: String,
        rows: u32,
        cols: u32,
    },
    Checkbox {
        checked: bool,
        indeterminate: bool,
    },
    Radio {
        checked: bool,
    },
    Range {
        value: f64,
        min: f64,
        max: f64,
        step: f64,
    },
    Select {
        selected_index: Option<usize>,
        label: String,
    },
    Button {
        label: String,
    },
}

/// Cold replaced-element payload stored out of line.
#[derive(Clone, Debug)]
pub enum ReplacedData {
    Image(ImageResourceState),
    Svg(Box<SvgSnapshot>),
    Canvas {
        canvas_id: u32,
        width: u32,
        height: u32,
    },
    Iframe {
        width: u32,
        height: u32,
    },
    FormControl(FormControlState),
}

/// Shadow root mode matching the DOM API.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShadowRootMode {
    Open,
    Closed,
}

/// Metadata stored for a shadow root node.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ShadowRootData {
    pub host: NodeId,
    pub mode: ShadowRootMode,
    pub slot_assignment_dirty: bool,
    pub author_styles_dirty: bool,
}

impl ShadowRootData {
    /// Create shadow root data for `host` with the given mode.
    pub fn new(host: NodeId, mode: ShadowRootMode) -> Self {
        Self {
            host,
            mode,
            slot_assignment_dirty: true,
            author_styles_dirty: true,
        }
    }
}

/// Element node data with cached selector inputs and cold replaced payloads.
pub struct ElementData {
    pub local_name: LocalName,
    pub ns: NamespaceId,
    pub prefix: Option<Prefix>,
    pub attrs: SmallVec<[AttrEntry; 4]>,
    pub id: Option<Atom>,
    pub classes: SmallVec<[Atom; 4]>,
    pub inline_style: Option<Arc<Locked<PropertyDeclarationBlock>>>,
    pub state: ElementState,
    pub selector_flags: Cell<ElementSelectorFlags>,
    pub stylo_data: ElementDataWrapper,
    pub shadow_root: Option<NodeId>,
    pub template_contents: Option<NodeId>,
    pub before_pseudo: Option<NodeId>,
    pub after_pseudo: Option<NodeId>,
    pub marker_pseudo: Option<NodeId>,
    pub replaced: Option<Box<ReplacedData>>,
}

impl ElementData {
    /// Create element data with no attributes or cached state.
    pub fn new(local_name: LocalName, ns: NamespaceId, prefix: Option<Prefix>) -> Self {
        Self {
            local_name,
            ns,
            prefix,
            attrs: SmallVec::new(),
            id: None,
            classes: SmallVec::new(),
            inline_style: None,
            state: ElementState::empty(),
            selector_flags: Cell::new(ElementSelectorFlags::empty()),
            stylo_data: ElementDataWrapper::default(),
            shadow_root: None,
            template_contents: None,
            before_pseudo: None,
            after_pseudo: None,
            marker_pseudo: None,
            replaced: None,
        }
    }

    /// Insert or replace an attribute value, syncing cached `id` and `class`.
    pub fn set_attr(
        &mut self,
        interner: &mut StringInterner,
        local: LocalName,
        ns: NamespaceId,
        prefix: Option<Prefix>,
        value: &str,
    ) {
        let affects_id_or_class = is_id_or_class_attr(&local, ns);
        let interned = interner.intern(value);
        let existing = self
            .attrs
            .iter()
            .position(|attr| attr.local == local && attr.ns == ns);
        match existing {
            Some(index) => {
                let entry = &mut self.attrs[index];
                entry.prefix = prefix;
                entry.value = interned;
            }
            None => self.attrs.push(AttrEntry {
                local,
                ns,
                prefix,
                value: interned,
            }),
        }
        if affects_id_or_class {
            self.sync_id_and_classes(interner);
        }
    }

    /// Remove the attribute matching `local` and `ns`.
    pub fn remove_attr(&mut self, local: &LocalName, ns: NamespaceId) {
        let affects_id = is_id_attr(local, ns);
        let affects_class = is_class_attr(local, ns);
        let before = self.attrs.len();
        self.attrs
            .retain(|attr| !(&attr.local == local && attr.ns == ns));
        if self.attrs.len() == before {
            return;
        }
        if affects_id {
            self.id = None;
        }
        if affects_class {
            self.classes.clear();
        }
    }

    /// Look up a no-namespace attribute value.
    pub fn attr<'a>(&self, interner: &'a StringInterner, local: &LocalName) -> Option<&'a str> {
        self.attr_ns(interner, local, NamespaceId::None)
    }

    /// Look up an attribute value in `ns`.
    pub fn attr_ns<'a>(
        &self,
        interner: &'a StringInterner,
        local: &LocalName,
        ns: NamespaceId,
    ) -> Option<&'a str> {
        self.attrs
            .iter()
            .find(|attr| &attr.local == local && attr.ns == ns)
            .map(|attr| interner.get(attr.value))
    }

    /// Whether a no-namespace attribute named `local` exists.
    pub fn has_attr(&self, local: &LocalName) -> bool {
        self.attrs
            .iter()
            .any(|attr| &attr.local == local && attr.ns == NamespaceId::None)
    }

    /// Rebuild cached `id` and `classes` atoms from the attribute list.
    pub fn sync_id_and_classes(&mut self, interner: &StringInterner) {
        self.id = None;
        self.classes.clear();
        for attr in &self.attrs {
            if is_id_attr(&attr.local, attr.ns) {
                self.id = Some(Atom::from(interner.get(attr.value)));
            } else if is_class_attr(&attr.local, attr.ns) {
                for part in interner.get(attr.value).split_ascii_whitespace() {
                    self.classes.push(Atom::from(part));
                }
            }
        }
    }
}

fn is_id_attr(local: &LocalName, ns: NamespaceId) -> bool {
    ns == NamespaceId::None && local == &local_name!("id")
}

fn is_class_attr(local: &LocalName, ns: NamespaceId) -> bool {
    ns == NamespaceId::None && local == &local_name!("class")
}

fn is_id_or_class_attr(local: &LocalName, ns: NamespaceId) -> bool {
    is_id_attr(local, ns) || is_class_attr(local, ns)
}

#[cfg(test)]
mod tests {
    use super::{ElementData, NamespaceId};
    use crate::text_buf::StringInterner;
    use markup5ever::{local_name, ns, Namespace, Prefix};
    use std::mem::size_of;
    use stylo_atoms::Atom;

    #[test]
    fn namespace_id_round_trips() {
        assert_eq!(size_of::<NamespaceId>(), 1);
        let cases = [
            (NamespaceId::Html, ns!(html)),
            (NamespaceId::Svg, ns!(svg)),
            (NamespaceId::MathMl, ns!(mathml)),
            (NamespaceId::XLink, ns!(xlink)),
            (NamespaceId::Xml, ns!(xml)),
            (NamespaceId::Xmlns, ns!(xmlns)),
            (NamespaceId::None, ns!()),
        ];
        for (id, namespace) in cases {
            assert_eq!(NamespaceId::from_markup5ever(&namespace), id);
            assert_eq!(id.to_markup5ever(), namespace);
        }
        assert!(NamespaceId::Html.is_html());
        assert!(!NamespaceId::Html.is_svg());
        assert!(NamespaceId::Svg.is_svg());
        assert!(!NamespaceId::Svg.is_html());
        let unknown = Namespace::from("https://example.test/custom");
        assert_eq!(NamespaceId::from_markup5ever(&unknown), NamespaceId::None);
    }

    #[test]
    fn string_interner_dedups_and_resolves() {
        let mut interner = StringInterner::new();
        assert!(interner.is_empty());
        let first = interner.intern("hello");
        let second = interner.intern("hello");
        assert_eq!(first, second);
        assert_eq!(interner.len(), 1);
        assert_eq!(interner.get(first), "hello");
        let other = interner.intern("world");
        assert_ne!(other, first);
        assert_eq!(interner.len(), 2);
        assert_eq!(interner.get(other), "world");
        let empty_a = interner.intern("");
        let empty_b = interner.intern("");
        assert_eq!(empty_a, empty_b);
        assert_eq!(interner.get(empty_a), "");
        let unicode = interner.intern("héllo 🌍");
        assert_eq!(interner.intern("héllo 🌍"), unicode);
        assert_eq!(interner.get(unicode), "héllo 🌍");
        assert_eq!(interner.len(), 4);
        interner.clear();
        assert!(interner.is_empty());
        assert_eq!(interner.len(), 0);
        let fresh = interner.intern("fresh");
        assert_eq!(interner.get(fresh), "fresh");
    }

    #[test]
    fn attributes_set_get_remove_and_sync_id_and_classes() {
        let mut interner = StringInterner::new();
        let mut element = ElementData::new(local_name!("div"), NamespaceId::Html, None);
        assert!(element.id.is_none());
        assert!(element.classes.is_empty());
        assert!(element.attrs.is_empty());

        element.set_attr(
            &mut interner,
            local_name!("id"),
            NamespaceId::None,
            None,
            "main",
        );
        element.set_attr(
            &mut interner,
            local_name!("class"),
            NamespaceId::None,
            None,
            "alpha  beta\tgamma",
        );
        assert_eq!(element.id, Some(Atom::from("main")));
        assert_eq!(
            element.classes.as_slice(),
            &[Atom::from("alpha"), Atom::from("beta"), Atom::from("gamma")]
        );
        assert_eq!(element.attrs.len(), 2);
        assert_eq!(element.attr(&interner, &local_name!("id")), Some("main"));
        assert_eq!(
            element.attr(&interner, &local_name!("class")),
            Some("alpha  beta\tgamma")
        );
        assert_eq!(element.attr(&interner, &local_name!("title")), None);
        assert!(element.has_attr(&local_name!("id")));
        assert!(element.has_attr(&local_name!("class")));
        assert!(!element.has_attr(&local_name!("title")));

        element.set_attr(
            &mut interner,
            local_name!("id"),
            NamespaceId::None,
            None,
            "secondary",
        );
        assert_eq!(element.attrs.len(), 2);
        assert_eq!(element.id, Some(Atom::from("secondary")));
        assert_eq!(
            element.attr(&interner, &local_name!("id")),
            Some("secondary")
        );

        element.set_attr(
            &mut interner,
            local_name!("class"),
            NamespaceId::None,
            None,
            "only",
        );
        assert_eq!(element.classes.as_slice(), &[Atom::from("only")]);

        let xlink = Prefix::from("xlink");
        element.set_attr(
            &mut interner,
            local_name!("href"),
            NamespaceId::XLink,
            Some(xlink.clone()),
            "https://example.test/",
        );
        assert_eq!(element.attr(&interner, &local_name!("href")), None);
        assert_eq!(
            element.attr_ns(&interner, &local_name!("href"), NamespaceId::XLink),
            Some("https://example.test/")
        );
        assert!(!element.has_attr(&local_name!("href")));
        let entry = element
            .attrs
            .iter()
            .find(|attr| attr.ns == NamespaceId::XLink)
            .expect("xlink attr exists");
        assert_eq!(entry.prefix, Some(xlink));
        assert_eq!(entry.value, interner.intern("https://example.test/"));

        element.remove_attr(&local_name!("id"), NamespaceId::Html);
        assert_eq!(element.id, Some(Atom::from("secondary")));
        element.remove_attr(&local_name!("id"), NamespaceId::None);
        assert!(element.id.is_none());
        assert_eq!(element.attr(&interner, &local_name!("id")), None);
        assert!(!element.has_attr(&local_name!("id")));
        assert_eq!(element.classes.as_slice(), &[Atom::from("only")]);

        element.remove_attr(&local_name!("class"), NamespaceId::None);
        assert!(element.classes.is_empty());
        assert!(!element.has_attr(&local_name!("class")));

        element.set_attr(
            &mut interner,
            local_name!("id"),
            NamespaceId::None,
            None,
            "keep",
        );
        element.remove_attr(&local_name!("title"), NamespaceId::None);
        assert_eq!(element.id, Some(Atom::from("keep")));
        assert_eq!(element.attrs.len(), 2);
    }
}
