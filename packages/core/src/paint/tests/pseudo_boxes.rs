// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The boxes of `::before` and `::after` have no DOM node, so paint finds their style another
//! way. Each case must look exactly like a child element with the same style.

use crate::DomHandle;

mod shadow;

pub(super) const WIDTH: u32 = 200;
pub(super) const HEIGHT: u32 = 120;
const GREEN_1X1: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR42mNgaGAAAAEEAIFOCxQJAAAAAElFTkSuQmCC";
const BOX: &str = "display:block;width:20px;height:20px;background:red";

pub(super) fn dom(html: &str) -> DomHandle {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(WIDTH, HEIGHT);
    dom.resolve_layout();
    dom.pump_resource_messages();
    dom.resolve_layout();
    dom
}

pub(super) fn pixels(dom: &DomHandle) -> Vec<u8> {
    let scene = dom.render_scene_raw(0, 0, 0, 0, false, false);
    let raster = crate::paint::scene_replay::SceneRasterizer::new();
    // Glyphs without their font are skipped silently, so the scene alone would compare
    // boxes and miss every difference in their text.
    raster.put_resources(&dom.render_scene_inline_resources(&scene, &[], &[]));
    let image = raster.rasterize(&scene, "rgba", 80, false);
    let (header, pixels) = image.split_at(image.len() - (WIDTH * HEIGHT * 4) as usize);
    assert_eq!(
        header.len(),
        8,
        "raw rasters start with their width and height"
    );
    pixels.to_vec()
}

/// Pixels drawn by the boxes under test, which are red or green. The page around them is
/// white with blue text, whose red and green channels are equal.
pub(super) fn inked(pixels: &[u8]) -> usize {
    pixels
        .chunks_exact(4)
        .filter(|pixel| pixel[0].abs_diff(pixel[1]) > 60)
        .count()
}

fn page(container: &str, rule: &str, child: &str) -> String {
    format!(
        "<!doctype html><style>body{{margin:0;background:#fff;color:#00f;\
         font:16px/20px monospace}}#a{{{container}}}{rule}</style><div id=a>{child}text</div>"
    )
}

fn assert_paints_like_a_child(container: &str, content: &str, style: &str) {
    let rule = format!("#a::before{{content:'{content}';{style}}}");
    let generated = pixels(&dom(&page(container, &rule, "")));
    let child_rule = format!("#a>span{{{style}}}");
    let child = format!("<span>{content}</span>");
    let element = pixels(&dom(&page(container, &child_rule, &child)));
    assert!(inked(&element) > 0, "the case draws nothing: {style}");
    assert!(
        generated == element,
        "in {{{container}}}, {{{style}}} drew {} pixels as a pseudo-element, {} as a child",
        inked(&generated),
        inked(&element)
    );
}

#[test]
fn a_block_pseudo_paints_its_background() {
    let rule = format!("#a::before{{content:'';{BOX}}}");
    let painted = pixels(&dom(&page("", &rule, "")));
    let is_red = |x: u32, y: u32| {
        let index = ((y * WIDTH + x) * 4) as usize;
        painted[index..index + 4] == [255, 0, 0, 255]
    };
    assert!(is_red(0, 0) && is_red(19, 19), "covers its corners");
    assert!(!is_red(20, 0) && !is_red(0, 20), "nothing more");
    assert_eq!(inked(&painted), 400);
}

#[test]
fn generated_text_paints_in_its_own_style() {
    for style in [
        "color:red",
        "color:red;font-size:32px",
        "color:red;font-weight:700",
        "color:red;text-decoration:underline",
        "color:red;text-transform:uppercase",
        "color:red;text-shadow:2px 2px lime",
        "color:red;opacity:.5",
        "-webkit-text-fill-color:red",
        "display:block;color:red",
        "float:right;color:red",
    ] {
        assert_paints_like_a_child("", "mm", style);
    }
}

#[test]
fn attr_content_paints_like_the_same_text() {
    for style in [
        "color:red",
        "display:block;width:40px;background:red;color:#0ff",
    ] {
        let rule = format!("#a::before{{content:attr(title);{style}}}");
        let html = page("", &rule, "").replace("<div id=a>", "<div id=a title=MM>");
        let element = page("", &format!("#a>span{{{style}}}"), "<span>MM</span>");
        let (generated, element) = (pixels(&dom(&html)), pixels(&dom(&element)));
        assert!(inked(&element) > 0, "the case draws nothing: {style}");
        assert!(generated == element, "{style}: {}", inked(&generated));
    }
}

#[test]
fn every_display_type_paints_its_box() {
    let sized = "width:40px;height:20px;padding:4px;border:2px solid maroon;background:red";
    for display in [
        "block",
        "inline-block",
        "flex",
        "inline-flex",
        "grid",
        "inline-grid",
        "flow-root",
        "table",
        "inline-table",
        "table-cell",
    ] {
        assert_paints_like_a_child("", "", &format!("display:{display};{sized}"));
    }
    assert_paints_like_a_child("", "", &format!("float:left;{sized}"));
    assert_paints_like_a_child("display:flex", "", "flex:0 0 30px;background:red");
    assert_paints_like_a_child("display:grid", "", &format!("width:30px;{BOX}"));
    assert_paints_like_a_child("display:contents", "", BOX);
}

#[test]
fn positioned_overlays_keep_their_stacking_level() {
    let container = "position:relative;z-index:0;width:120px;height:60px;background:#ddf";
    for level in ["auto", "-1", "1"] {
        let overlay = format!("position:absolute;inset:0;z-index:{level}");
        assert_paints_like_a_child(
            container,
            "",
            &format!("{overlay};background:red;opacity:.5;border-radius:12px"),
        );
        assert_paints_like_a_child(
            container,
            "",
            &format!("{overlay};background:linear-gradient(90deg,red,lime)"),
        );
    }
    let sticky = format!("position:sticky;top:0;{BOX}");
    assert_paints_like_a_child("", "MM", &sticky);
}

#[test]
fn box_effects_apply_once_and_to_the_whole_box() {
    for effect in [
        "opacity:.5",
        "filter:hue-rotate(90deg)",
        "clip-path:circle(8px)",
        "mix-blend-mode:multiply",
        "transform:translate(30px,10px) rotate(30deg)",
        "mask-image:linear-gradient(90deg,#000 50%,transparent 50%)",
        "border-radius:8px;overflow:hidden",
        "margin:12px;box-shadow:0 0 0 4px maroon,4px 4px 6px red",
        "margin:12px;outline:3px solid maroon;outline-offset:2px",
    ] {
        assert_paints_like_a_child("", "MMMM", &format!("{BOX};{effect}"));
    }
}

#[test]
fn effects_of_the_element_reach_a_box_positioned_outside_it() {
    let overlay = format!("position:absolute;left:60px;top:40px;{BOX}");
    assert_paints_like_a_child("opacity:.5", "", &overlay);
    assert_paints_like_a_child("display:inline;opacity:.5", "", &overlay);
    let masked = "mask-image:linear-gradient(90deg,#000 50%,transparent 50%);width:30px";
    assert_paints_like_a_child(masked, "", BOX);
}

#[test]
fn visibility_belongs_to_the_pseudo() {
    let hidden = format!("#a::before{{content:'';visibility:hidden;{BOX}}}");
    assert_eq!(inked(&pixels(&dom(&page("", &hidden, "")))), 0);
    let transparent = format!("#a::before{{content:'';opacity:0;{BOX}}}");
    assert_eq!(inked(&pixels(&dom(&page("", &transparent, "")))), 0);
    let shown = format!("visibility:visible;{BOX}");
    assert_paints_like_a_child("visibility:hidden", "", &shown);
}

#[test]
fn inline_pseudos_paint_their_box_behind_their_text() {
    for style in [
        "background:red",
        "padding:0 6px;border:2px solid maroon;background:red;border-radius:4px",
        "padding:0 6px;background:linear-gradient(red,lime)",
        "margin:0 9px;background:red;opacity:.5",
    ] {
        assert_paints_like_a_child("", "MM", style);
        assert_paints_like_a_child("width:60px;overflow-wrap:anywhere", "MMMMMMMM", style);
    }
    assert_paints_like_a_child("", "", "padding:0 8px;background:red");
}

#[test]
fn image_backgrounds_and_masks_load_for_pseudos() {
    let svg = "url(\"data:image/svg+xml,<svg xmlns='http://www.w3.org/2000/svg' width='8' \
               height='8'><rect width='4' height='8' fill='red'/></svg>\")";
    let png = format!("url(data:image/png;base64,{GREEN_1X1})");
    let sized = "display:block;width:40px;height:20px";
    assert_paints_like_a_child("", "", &format!("{sized};background:{svg}"));
    assert_paints_like_a_child("", "", &format!("{sized};background:{png}"));
    assert_paints_like_a_child("", "", &format!("{BOX};mask-image:{svg}"));

    let remote = "#a::before{content:'';background:url(/before.png)}\
                  #a::after{content:'';mask-image:url(/after.png)}";
    let dom = DomHandle::new(&page("", remote, ""), "https://test.example/");
    dom.resolve_layout();
    assert_eq!(dom.pending_images_count(), 2);
}

#[test]
fn a_pseudo_background_uses_an_image_that_an_img_loaded() {
    let url = format!("data:image/png;base64,{GREEN_1X1}");
    let sized = "display:block;width:40px;height:20px";
    let rule = format!("#a::before{{content:'';{sized};background:url({url})}}");
    let img = format!("<img src='{url}' style='display:none'>");
    assert_eq!(inked(&pixels(&dom(&page("", &rule, &img)))), 800);
}

#[test]
fn a_restyled_pseudo_box_matches_a_fresh_page() {
    let html = |class: &str| {
        format!(
            "<!doctype html><style>body{{margin:0}}#a{{height:60px}}#a::after{{content:'';\
             position:absolute;left:0;top:0;width:80px;height:20px;background:red;opacity:0;\
             transform:scaleX(0)}}#a.on::after{{opacity:1;transform:translateX(9px)}}</style>\
             <div id=a class='{class}'></div>"
        )
    };
    let live = dom(&html(""));
    assert_eq!(inked(&pixels(&live)), 0);
    let node = live.query_selector("#a").unwrap() as u32;
    live.set_attribute(node, "class", "on");
    live.resolve_layout();
    let restyled = pixels(&live);
    assert_eq!(inked(&restyled), 1600);
    assert!(restyled == pixels(&dom(&html("on"))));
}

#[test]
fn a_recolored_pseudo_box_is_damage_beside_another_restyle() {
    let live = dom(
        "<!doctype html><style>#a.on{background:red}#b::before{content:'';position:absolute;\
         left:90px;top:90px;width:20px;height:20px}#b.on::before{background:red}</style>\
         <p id=a>a</p><p id=b>b</p>",
    );
    live.take_damage_summary();
    let ids = ["#a", "#b"].map(|id| live.query_selector(id).unwrap() as u32);
    for id in ids {
        live.set_attribute(id, "class", "on");
    }
    live.resolve_layout();
    let summary: serde_json::Value =
        serde_json::from_str(&live.take_damage_summary()).expect("damage summary");
    assert_eq!(summary["layout"], serde_json::json!([]), "{summary}");
    let painted = summary["paint"].as_array().expect("paint ids");
    assert!(
        ids.iter().all(|id| painted.contains(&(*id).into())),
        "{summary}"
    );
}

#[test]
fn a_pinned_pseudo_stops_scrolled_frames_from_shifting() {
    let pinned = |rule: &str| {
        let html = format!("<!doctype html><style>{rule}</style><p>text</p>");
        dom(&html).pinned_rects()
    };
    assert_eq!(pinned("p::before{content:'x'}"), Some(Vec::new()));
    assert_eq!(pinned("p::before{content:'';position:fixed}"), None);
    let fixed = "p::before{content:'';background:red fixed}";
    assert_eq!(pinned(fixed), None);
}
