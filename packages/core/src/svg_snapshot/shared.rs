// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The pictures of inline SVGs. Pages repeat a few icons thousands of times, so equal ones share a
//! picture, and only what is drawn or measured is parsed.

use std::cell::OnceCell;
use std::rc::Rc;
use std::sync::Arc;

use rustc_hash::{FxHashMap, FxHashSet};
use wave_dom::element::SvgSnapshot;
use wave_dom::{Document, NodeId};

use super::{natural_size, parse_svg_with_images, synthetic_id, written_elements, SvgImages, SvgSource};

#[cfg(test)]
thread_local! {
    pub(crate) static TREES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// What all inline SVGs with the same source show.
/// The source has the styles in it, so it says all there is to know but fonts and other images.
pub(crate) struct SharedSvg {
    source: Rc<str>,
    id_prefix: String,
    size: Option<SvgSnapshot>,
    borrowed: Vec<String>,
    has_images: bool,
    has_text: bool,
    tree: OnceCell<Option<Arc<usvg::Tree>>>,
}

fn has_image_references(text: &str) -> bool {
    text.contains("<image") || text.contains("<feImage")
}

fn parse(source: &str, images: &SvgImages) -> Option<Arc<usvg::Tree>> {
    #[cfg(test)]
    TREES.set(TREES.get() + 1);
    Some(parse_svg_with_images(source, images).ok()?.tree)
}

impl SharedSvg {
    fn new(source: &SvgSource, id_prefix: &str, images: &SvgImages) -> Self {
        let text = source.text.as_str();
        let has_images = has_image_references(text);
        // Only the document has the bytes of other images, and it is not at hand when the SVG is
        // drawn.
        let tree = has_images.then(|| parse(text, images));
        Self {
            source: text.into(),
            id_prefix: id_prefix.to_string(),
            size: natural_size(text),
            borrowed: source.borrowed.iter().map(|(id, _)| id.clone()).collect(),
            has_images,
            has_text: text.contains("<text"),
            tree: tree.map_or_else(OnceCell::new, OnceCell::from),
        }
    }

    pub(crate) fn size(&self) -> Option<SvgSnapshot> {
        self.size
    }

    pub(crate) fn has_images(&self) -> bool {
        self.has_images
    }

    fn tree(&self) -> Option<&Arc<usvg::Tree>> {
        let parse = || parse(&self.source, &SvgImages::default());
        self.tree.get_or_init(parse).as_ref()
    }
}

/// What an id found that SVGs take from elsewhere in the document. They change when that does,
/// although nothing in them is dirty.
#[derive(Default)]
struct Borrowed {
    target: Option<NodeId>,
    roots: FxHashSet<NodeId>,
}

/// The picture of each inline SVG that has a box. A picture leaves `by_source` with the last SVG
/// that shows it, so there are never more of them than there are different icons on the page.
#[derive(Default)]
pub(crate) struct InlineSvgs {
    shown: FxHashMap<NodeId, Rc<SharedSvg>>,
    by_source: FxHashMap<Rc<str>, Rc<SharedSvg>>,
    borrowed: FxHashMap<String, Borrowed>,
    outdated: FxHashSet<NodeId>,
}

impl InlineSvgs {
    pub(crate) fn keys(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.shown
            .keys()
            .copied()
            .chain(self.outdated.iter().copied())
    }

    pub(crate) fn get(&self, root: NodeId) -> Option<&SharedSvg> {
        self.shown.get(&root).map(|svg| &**svg)
    }

    /// What to draw for the SVG at `root`. The first one that asks for a picture has it parsed.
    /// It is `None` for a source that cannot be parsed, too.
    pub(crate) fn tree(&self, root: NodeId) -> Option<&Arc<usvg::Tree>> {
        self.get(root)?.tree()
    }

    /// The id that `node` got in the tree of the SVG at `root`. It counts elements, because the
    /// numbers of nodes would make every icon differ from its equals.
    pub(crate) fn synthetic_id(
        &self,
        doc: &Document,
        root: NodeId,
        node: NodeId,
    ) -> Option<String> {
        let index = written_elements(doc, root).position(|written| written == node)?;
        Some(synthetic_id(&self.get(root)?.id_prefix, index))
    }

    /// Show `source` at `root`.
    /// The result is `None` if that shows it already.
    pub(crate) fn show(
        &mut self,
        root: NodeId,
        source: SvgSource,
        id_prefix: &str,
        images: &SvgImages,
    ) -> Option<Rc<SharedSvg>> {
        self.outdated.remove(&root);
        let has_images = has_image_references(&source.text);
        let known = if has_images {
            None
        } else {
            self.by_source.get(&*source.text).cloned()
        };
        let svg = known.unwrap_or_else(|| {
            let svg = Rc::new(SharedSvg::new(&source, id_prefix, images));
            if !has_images {
                self.by_source.insert(svg.source.clone(), svg.clone());
            }
            svg
        });
        let old = self.shown.get(&root);
        let is_same = old.is_some_and(|old| Rc::ptr_eq(old, &svg));
        if !is_same {
            self.leave(root);
            self.shown.insert(root, svg.clone());
        }
        self.borrow(root, source.borrowed);
        (!is_same).then_some(svg)
    }

    /// Forget the SVG at `root`, which is gone or has no box, and its picture if no other shows it.
    /// Any node is fine here.
    pub(crate) fn leave(&mut self, root: NodeId) {
        self.outdated.remove(&root);
        let Some(svg) = self.shown.remove(&root) else {
            return;
        };
        for id in &svg.borrowed {
            let Some(borrowed) = self.borrowed.get_mut(id) else {
                continue;
            };
            borrowed.roots.remove(&root);
            if borrowed.roots.is_empty() {
                self.borrowed.remove(id);
            }
        }
        // `svg` here and the one in `by_source` are then the only two.
        // One that was evicted is in there no more, or another has its place.
        let kept = self.by_source.get(&svg.source);
        if kept.is_some_and(|kept| Rc::ptr_eq(kept, &svg)) && Rc::strong_count(&svg) == 2 {
            self.by_source.remove(&svg.source);
        }
    }

    fn borrow(&mut self, root: NodeId, borrowed: Vec<(String, Option<NodeId>)>) {
        for (id, target) in borrowed {
            let known = self.borrowed.entry(id).or_default();
            if known.target != target {
                // The others still show what the id found before, and nothing else would tell
                // once this one is noted.
                self.outdated.extend(&known.roots);
                self.outdated.remove(&root);
                known.target = target;
            }
            known.roots.insert(root);
        }
    }

    /// The SVGs that borrow something in `changed`, which has all ancestors of what changed, or an
    /// id that finds another element by now.
    pub(crate) fn borrowing(&self, doc: &Document, changed: &FxHashSet<NodeId>) -> Vec<NodeId> {
        let is_outdated = |(id, borrowed): &(&String, &Borrowed)| {
            borrowed
                .target
                .is_some_and(|target| changed.contains(&target))
                || doc.get_element_by_id(id) != borrowed.target
        };
        let outdated = self.borrowed.iter().filter(is_outdated);
        outdated
            .flat_map(|(_, borrowed)| borrowed.roots.iter().copied())
            .collect()
    }

    pub(crate) fn borrows(&self) -> bool {
        !self.borrowed.is_empty()
    }

    /// Have the picture of `root` parsed again when it is next shown, because an image in it
    /// arrived. Its source does not tell.
    pub(crate) fn evict(&mut self, root: NodeId) {
        if let Some(svg) = self.shown.get(&root) {
            self.by_source.remove(&svg.source);
        }
    }

    /// Have the pictures that can have text in them made again with the fonts that there are now.
    /// Other icons do not care, and a page can load a dozen fonts.
    pub(crate) fn outdate_text(&mut self) {
        let has_text = |svg: &Rc<SharedSvg>| svg.has_text || svg.has_images;
        self.by_source.retain(|_, svg| !has_text(svg));
        let texts = self.shown.iter().filter(|(_, svg)| has_text(svg));
        self.outdated.extend(texts.map(|(&root, _)| root));
    }

    pub(crate) fn outdate(&mut self, roots: Vec<NodeId>) {
        self.outdated.extend(roots);
    }

    pub(crate) fn has_outdated(&self) -> bool {
        !self.outdated.is_empty()
    }

    pub(crate) fn outdated_roots(&self) -> Vec<NodeId> {
        let mut roots: Vec<NodeId> = self.outdated.iter().copied().collect();
        roots.sort_unstable_by_key(|root| root.raw());
        roots
    }

    pub(crate) fn take_outdated(&mut self) -> Vec<NodeId> {
        let mut roots: Vec<NodeId> = std::mem::take(&mut self.outdated).into_iter().collect();
        roots.sort_unstable_by_key(|root| root.raw());
        roots
    }

    /// How many SVGs have a picture.
    /// The second number is how many different ones they share.
    #[cfg(test)]
    pub(crate) fn counts(&self) -> (usize, usize) {
        (self.shown.len(), self.by_source.len())
    }
}
