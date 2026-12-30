// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use html5ever::local_name;
use wave_dom::{NamespaceId, NodeId};

use super::template_resources::offline_document;

const SHARED: &str = "https://template.test/shared.png";
const OTHER: &str = "https://template.test/other.png";

#[test]
fn a_node_that_goes_stops_waiting_and_the_others_go_on() {
    let mut doc = offline_document(&format!(
        "<!doctype html><p><img src='{SHARED}'><img src='{SHARED}'><img src='{OTHER}'></p>"
    ));
    let is_image = |id: NodeId| {
        let element = doc.element(id);
        element.is_some_and(|element| &**doc.tag_name(element) == "img")
    };
    let nodes = doc.iter_nodes().map(|(id, _)| id);
    let mut images: Vec<NodeId> = nodes.filter(|&id| is_image(id)).collect();
    images.sort_unstable();
    let [first, second, third] = images[..] else {
        panic!("{} images", images.len());
    };
    assert_eq!(doc.pending_image_nodes(SHARED), [first, second]);

    doc.detach_node(first);
    assert_eq!(doc.pending_image_nodes(SHARED), [second]);
    assert_eq!(doc.pending_image_nodes(OTHER), [third]);
    assert!(!doc.node_has_pending_image(first));
    assert!(doc.node_has_pending_image(second));

    doc.detach_node(third);
    assert!(doc.pending_image_nodes(OTHER).is_empty());
    assert_eq!(doc.pending_images_count(), 1);

    let parent = doc.links(second).and_then(|links| links.parent);
    assert!(doc.append_child(parent.expect("the paragraph"), first));
    assert!(doc.append_child(parent.expect("the paragraph"), second));
    assert_eq!(doc.pending_image_nodes(SHARED), [first, second]);

    doc.set_attr(second, local_name!("src"), NamespaceId::None, None, OTHER);
    doc.load_image_for_node(second);
    assert_eq!(doc.pending_image_nodes(SHARED), [first]);
    assert_eq!(doc.pending_image_nodes(OTHER), [second]);
}
