// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![cfg(test)]

use crate::DomHandle;

fn red(width: u32, height: u32) -> Vec<u8> {
    [255, 0, 0, 255].repeat((width * height) as usize)
}

fn draw(dom: &DomHandle, canvas: u32, source: u32) -> Vec<u8> {
    let ops = format!(
        r#"[{{"o":"resize","a":[2,1]}},{{"o":"drawImage","s":"img","id":{source},"oc":true,"a":[0,0,2,1,0,0,2,1]}}]"#
    );
    dom.canvas_apply_ops(canvas, &ops);
    dom.canvas_get_image_data(canvas, 0, 0, 1, 1)
}

#[test]
fn a_canvas_does_not_draw_an_iframe_framebuffer() {
    let dom = DomHandle::new(
        "<!doctype html><iframe width=2 height=1></iframe><canvas width=2 height=1></canvas>",
        "https://page.test/",
    );
    let iframe = dom.query_selector("iframe").unwrap() as u32;
    let canvas = dom.query_selector("canvas").unwrap() as u32;
    assert_eq!(dom.set_iframe_image(iframe, 2, 1, &red(2, 1)), 1);
    assert_eq!(draw(&dom, canvas, iframe), vec![0, 0, 0, 0]);
}

#[test]
fn a_canvas_still_draws_another_canvas() {
    let dom = DomHandle::new(
        "<!doctype html><canvas id=a width=2 height=1></canvas><canvas id=b width=2 height=1></canvas>",
        "https://page.test/",
    );
    let a = dom.query_selector("#a").unwrap() as u32;
    let b = dom.query_selector("#b").unwrap() as u32;
    dom.canvas_apply_ops(a, r#"[{"o":"resize","a":[2,1]},{"o":"fillStyle","g":{"k":"color","c":"red"}},{"o":"fillRect","a":[0,0,2,1]}]"#);
    let ops = format!(
        r#"[{{"o":"resize","a":[2,1]}},{{"o":"drawImage","s":"canvas","id":{a},"a":[0,0,2,1,0,0,2,1]}}]"#
    );
    dom.canvas_apply_ops(b, &ops);
    assert_eq!(
        dom.canvas_get_image_data(b, 0, 0, 1, 1),
        vec![255, 0, 0, 255]
    );
}

#[test]
fn a_canvas_draws_the_picture_its_source_has_now() {
    const RED: [u8; 4] = [255, 0, 0, 255];
    const BLUE: [u8; 4] = [0, 0, 255, 255];
    let png =
        |color: [u8; 4]| crate::paint::screenshot::encode_png(&color.repeat(2), 2, 1).expect("png");
    let dom = DomHandle::new(
        "<!doctype html><img src='/red.png'><canvas id=a></canvas><canvas id=b></canvas>",
        "https://page.test/",
    );
    dom.resolve_layout();
    let img = dom.query_selector("img").unwrap() as u32;
    let a = dom.query_selector("#a").unwrap() as u32;
    let b = dom.query_selector("#b").unwrap() as u32;
    assert!(dom.deliver_resource(1, png(RED)));
    assert_eq!(draw(&dom, a, img), RED);
    assert!(dom.set_attribute(img, "src", "/blue.png"));
    assert_eq!(draw(&dom, a, img), [0; 4], "the new image is not there yet");
    assert!(dom.deliver_resource(2, png(BLUE)));
    assert_eq!(draw(&dom, a, img), BLUE);
    assert!(dom.set_attribute(img, "src", "/red.png"));
    assert_eq!(draw(&dom, a, img), RED);

    let copy = format!(
        r#"[{{"o":"resize","a":[2,1]}},{{"o":"drawImage","s":"canvas","id":{a},"a":[0,0]}}]"#
    );
    dom.canvas_apply_ops(b, &copy);
    assert_eq!(dom.canvas_get_image_data(b, 0, 0, 1, 1), RED);
    assert!(dom.set_attribute(img, "src", "/blue.png"));
    draw(&dom, a, img);
    dom.canvas_apply_ops(b, &copy);
    assert_eq!(dom.canvas_get_image_data(b, 0, 0, 1, 1), BLUE);
}

#[test]
fn an_svg_is_drawn_with_the_pixels_of_the_canvas() {
    const RED: [u8; 4] = [255, 0, 0, 255];
    const BLUE: [u8; 4] = [0, 0, 255, 255];
    let draw = |size: &str, ops: &str, points: [(i32, i32); 4]| {
        let dom = DomHandle::new(
            "<!doctype html><img src='/a.svg'><canvas></canvas>",
            "https://page.test/",
        );
        dom.resolve_layout();
        let svg = format!(
            "<svg xmlns='http://www.w3.org/2000/svg' {size}><rect width='50%' height='100%' \
             fill='red'/><rect x='50%' width='50%' height='100%' fill='blue'/></svg>"
        );
        assert!(dom.deliver_resource(1, svg.into_bytes()));
        let img = dom.query_selector("img").unwrap() as u32;
        let canvas = dom.query_selector("canvas").unwrap() as u32;
        let ops = ops.replace(
            "IMG",
            &format!(r#""o":"drawImage","s":"img","id":{img},"oc":true"#),
        );
        dom.canvas_apply_ops(canvas, &format!(r#"[{{"o":"resize","a":[40,40]}},{ops}]"#));
        points.map(|(x, y)| dom.canvas_get_image_data(canvas, x, y, 1, 1))
    };
    let own_size = "width='4' height='4'";
    let small = draw(
        own_size,
        r#"{IMG,"a":[0,0]}"#,
        [(1, 3), (2, 3), (4, 3), (1, 4)],
    );
    assert_eq!(small, [RED, BLUE, [0; 4], [0; 4]]);
    let points = [(19, 39), (20, 39), (0, 0), (39, 0)];
    let large = [RED, BLUE, RED, BLUE];
    assert_eq!(draw(own_size, r#"{IMG,"a":[0,0,40,40]}"#, points), large);
    assert_eq!(
        draw(own_size, r#"{IMG,"a":[1,1,2,2,0,0,40,40]}"#, points),
        large
    );
    let scaled = r#"{"o":"scale","a":[10,10]},{IMG,"a":[0,0]}"#;
    assert_eq!(draw(own_size, scaled, points), large);
    // Without a size of its own, the image takes that of the canvas.
    let whole = r#"{IMG,"a":[0,0]}"#;
    assert_eq!(draw("", whole, points), large);
    let wide = draw(
        "viewBox='0 0 40 20'",
        whole,
        [(19, 19), (20, 19), (0, 20), (39, 20)],
    );
    assert_eq!(wide, [RED, BLUE, [0; 4], [0; 4]]);
}

#[test]
fn srcdoc_paints_inside_the_content_box_until_a_frame_bitmap_arrives() {
    let dom = DomHandle::new(
        r#"<!doctype html><style>body{margin:0;background:lime}iframe{display:block;border:2px solid black}</style>
        <iframe width=30 height=20 srcdoc="<style>body{margin:0}div{width:60px;height:60px;background:blue}</style><div></div>"></iframe>"#,
        "https://page.test/",
    );
    dom.set_viewport(80, 60);
    dom.resolve_layout();
    let raster = crate::paint::scene_replay::SceneRasterizer::new();
    let render = || {
        let scene = dom.render_scene_raw(0, 0, 0, 0, false, false);
        raster.rasterize(&scene, "rgba", 80, false)
    };
    let pixel = |x: usize| 8 + (10 * 80 + x) * 4; // Skip the RGBA width and height.
    let rgba = render();
    assert_eq!(&rgba[pixel(1)..pixel(2)], &[0, 0, 0, 255]);
    assert_eq!(&rgba[pixel(5)..pixel(6)], &[0, 0, 255, 255]);
    assert_eq!(&rgba[pixel(40)..pixel(41)], &[0, 255, 0, 255]);

    let iframe = dom.query_selector("iframe").unwrap() as u32;
    assert_eq!(dom.set_iframe_image(iframe, 30, 20, &red(30, 20)), 1);
    assert_eq!(&render()[pixel(5)..pixel(6)], &[255, 0, 0, 255]);
}

#[test]
fn a_srcdoc_frame_paints_the_srcdoc_frame_inside_it() {
    let dom = DomHandle::new(
        r#"<!doctype html><style>body{margin:0}iframe{display:block;border:0}</style>
        <iframe width=30 height=20 srcdoc="<body style='margin:0'><iframe style='display:block;border:0' width=20 height=20 srcdoc='<body style=background:blue>'></iframe>"></iframe>"#,
        "https://page.test/",
    );
    dom.set_viewport(80, 60);
    dom.resolve_layout();
    let raster = crate::paint::scene_replay::SceneRasterizer::new();
    let scene = dom.render_scene_raw(0, 0, 0, 0, false, false);
    let rgba = raster.rasterize(&scene, "rgba", 80, false);
    let pixel = |x: usize| 8 + (10 * 80 + x) * 4; // Skip the RGBA width and height.
    assert_eq!(&rgba[pixel(10)..pixel(11)], &[0, 0, 255, 255]);
    assert_eq!(&rgba[pixel(25)..pixel(26)], &[255, 255, 255, 255]);
}

#[test]
fn set_iframe_image_matching_resolved_box_skips_relayout_and_paints() {
    let dom = DomHandle::new(
        "<!doctype html><style>body{margin:0}iframe{border:0;display:block}</style><iframe width=20 height=10></iframe>",
        "https://page.test/",
    );
    dom.resolve_layout();
    assert_eq!(dom.resolve_counts()[0], 1);
    dom.take_damage_summary();
    let iframe = dom.query_selector("iframe").unwrap() as u32;
    assert_eq!(dom.set_iframe_image(iframe, 20, 10, &red(20, 10)), 1);
    let damage: serde_json::Value =
        serde_json::from_str(&dom.take_damage_summary()).expect("damage summary json");
    let paint_ids: Vec<u32> = damage["paint"]
        .as_array()
        .expect("paint ids")
        .iter()
        .map(|id| id.as_u64().expect("node id") as u32)
        .collect();
    assert!(
        paint_ids.contains(&iframe),
        "matching-size iframe bitmap must report paint damage: {damage}"
    );
    dom.discover_pending_images();
    assert_eq!(
        dom.resolve_counts()[0],
        1,
        "matching OOPIF bitmap must not force a second full layout resolve"
    );
    let scene = dom.render_scene_raw(0, 0, 0, 0, false, false);
    let raster = crate::paint::scene_replay::SceneRasterizer::new();
    let rgba = raster.rasterize(&scene, "rgba", 80, false);
    // Top-left pixel inside the 20x10 iframe at (5, 5) must be solid red.
    let idx = (5 * 1280 + 5) * 4;
    assert_eq!(&rgba[idx..idx + 4], &[255, 0, 0, 255]);
}

#[test]
fn set_iframe_image_matching_content_box_skips_relayout() {
    let dom = DomHandle::new(
        "<!doctype html><style>body{margin:0}iframe{border:5px solid #000;display:block}</style><iframe width=20 height=10></iframe>",
        "https://page.test/",
    );
    dom.resolve_layout();
    assert_eq!(dom.resolve_counts()[0], 1);
    let iframe = dom.query_selector("iframe").unwrap() as u32;
    assert_eq!(dom.set_iframe_image(iframe, 20, 10, &red(20, 10)), 1);
    dom.discover_pending_images();
    assert_eq!(
        dom.resolve_counts()[0],
        1,
        "content-box match on bordered iframe must not force a relayout"
    );
}

#[test]
fn set_iframe_image_mismatched_dims_still_dirties_layout() {
    let dom = DomHandle::new(
        "<!doctype html><iframe width=20 height=10></iframe>",
        "https://page.test/",
    );
    dom.resolve_layout();
    assert_eq!(dom.resolve_counts()[0], 1);
    let iframe = dom.query_selector("iframe").unwrap() as u32;
    assert_eq!(dom.set_iframe_image(iframe, 80, 40, &red(80, 40)), 1);
    dom.resolve_layout();
    assert_eq!(dom.resolve_counts()[0], 2);
}

#[test]
fn a_source_without_a_clean_flag_taints_the_canvas() {
    let png = crate::paint::screenshot::encode_png(&red(2, 1), 2, 1).expect("png");
    let dom = DomHandle::new(
        "<!doctype html><img src='/red.png'><canvas id=a width=2 height=1></canvas>",
        "https://page.test/",
    );
    dom.resolve_layout();
    let img = dom.query_selector("img").unwrap() as u32;
    let canvas = dom.query_selector("#a").unwrap() as u32;
    assert!(dom.deliver_resource(1, png));
    dom.canvas_apply_ops(
        canvas,
        &format!(
            r#"[{{"o":"resize","a":[2,1]}},{{"o":"drawImage","s":"img","id":{img},"a":[0,0]}}]"#
        ),
    );
    assert_eq!(
        dom.canvas_get_image_data(canvas, 0, 0, 1, 1),
        vec![0, 0, 0, 0]
    );
    dom.canvas_apply_ops(
        canvas,
        &format!(
            r#"[{{"o":"resize","a":[2,1]}},{{"o":"drawImage","s":"img","id":{img},"oc":true,"a":[0,0]}}]"#
        ),
    );
    assert_eq!(
        dom.canvas_get_image_data(canvas, 0, 0, 1, 1),
        vec![255, 0, 0, 255]
    );
}
