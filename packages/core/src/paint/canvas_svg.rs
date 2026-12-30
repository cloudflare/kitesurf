// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! SVG images as canvas sources, rasterized for the pixels that a draw covers.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use kurbo::Affine;
use peniko::ImageAlphaType;
use vello_cpu::{PixelMetadata, Pixmap};
use wave_dom::NaturalSize;
use wave_layout::geometry::PhysicalRect;

use crate::paint::scene_record::RecordingScene;
use crate::paint::screenshot::{rasterize_recording, RenderSize};
use crate::paint::wave_sink::WaveRecordingSink;
use crate::wave_doc::{CoreImageData, WaveDoc};

/// An `<img>` with an SVG, which has no pixels until its size on the canvas is known.
#[derive(Clone)]
pub struct SvgSource {
    doc: Rc<RefCell<WaveDoc>>,
    image: CoreImageData,
    tree: Arc<usvg::Tree>,
}

/// The pixels to make of an SVG: its size, where it goes in the pixmap, and the pixmap's size.
pub(crate) struct SvgView {
    pub size: (f64, f64),
    pub transform: Affine,
    pub width: u32,
    pub height: u32,
}

/// Equal keys give equal pixels while the tree at that address is alive.
#[derive(PartialEq, Eq, Hash)]
pub(crate) struct SvgKey {
    tree: usize,
    size: [u64; 2],
    transform: [u64; 6],
    pixels: [u32; 2],
}

impl SvgSource {
    /// `None` if `image` is not an SVG.
    pub(crate) fn new(doc: &Rc<RefCell<WaveDoc>>, image: &CoreImageData) -> Option<Self> {
        let CoreImageData::Svg { tree, .. } = image else {
            return None;
        };
        Some(Self {
            doc: doc.clone(),
            image: image.clone(),
            tree: tree.clone(),
        })
    }

    pub(crate) fn tree(&self) -> &Arc<usvg::Tree> {
        &self.tree
    }

    /// The size of the image in canvas units. The canvas gives what the image leaves open.
    pub(crate) fn size(&self, canvas: (f64, f64)) -> (f64, f64) {
        concrete_size(self.image.natural_size(), canvas)
    }

    pub(crate) fn key(&self, view: &SvgView) -> SvgKey {
        SvgKey {
            tree: Arc::as_ptr(&self.tree) as usize,
            size: [view.size.0.to_bits(), view.size.1.to_bits()],
            transform: view.transform.as_coeffs().map(f64::to_bits),
            pixels: [view.width, view.height],
        }
    }

    pub(crate) fn rasterize(&self, view: &SvgView) -> Option<Pixmap> {
        let mut scene = RecordingScene::for_replay();
        scene.raw_images = true;
        scene.set_viewport(view.width, view.height, 0, 0);
        let doc = self.doc.try_borrow().ok()?;
        let frame = PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: view.width as f32,
            height: view.height as f32,
        };
        WaveRecordingSink::for_frame(&mut scene, &doc, frame).paint_image_at(
            view.transform,
            view.size,
            &self.image,
        );
        drop(doc);
        let size = RenderSize::new(view.width, view.height).ok()?;
        let pixels = rasterize_recording(scene, size).ok()?;
        Some(Pixmap::from_parts(
            pixels,
            view.width as u16,
            view.height as u16,
            PixelMetadata::new(ImageAlphaType::AlphaPremultiplied, true),
        ))
    }
}

fn concrete_size(natural: NaturalSize, canvas: (f64, f64)) -> (f64, f64) {
    let ratio = natural.aspect_ratio.map(f64::from).filter(|r| *r > 0.0);
    match (natural.width.map(f64::from), natural.height.map(f64::from)) {
        (Some(width), Some(height)) => (width, height),
        (Some(width), None) => (width, ratio.map_or(canvas.1, |r| width / r)),
        (None, Some(height)) => (ratio.map_or(canvas.0, |r| height * r), height),
        (None, None) => match ratio {
            Some(r) if canvas.0 > canvas.1 * r => (canvas.1 * r, canvas.1),
            Some(r) => (canvas.0, canvas.0 / r),
            None => canvas,
        },
    }
}
