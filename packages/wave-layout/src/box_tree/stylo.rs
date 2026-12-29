//! Stylo `ComputedValues` reads on pseudo sources, to delete with Stylo.

use style::properties::ComputedValues;
use style::servo_arc::Arc as ServoArc;
use wave_dom::Document;

use super::PseudoSource;

impl PseudoSource {
    pub fn style(&self, doc: &Document) -> Option<ServoArc<ComputedValues>> {
        let parent = self.parent.and_then(|(node, pseudo)| match pseudo {
            Some(pseudo) => doc.probe_pseudo_style(node, pseudo),
            None => doc.computed_style(node),
        });
        match parent {
            Some(parent) => doc.nested_pseudo_style(self.origin, self.pseudo, &parent),
            None => doc.probe_pseudo_style(self.origin, self.pseudo),
        }
    }
}
