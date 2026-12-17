// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shared `Rc` float levels: zero-copy install, detach, and copy-on-write on mutation.

use super::*;
use std::rc::Rc;

#[test]
fn install_shared_rgba32f_topdown_is_zero_copy_and_detachable() {
    let (w, h) = (4u32, 4u32);
    let pattern: Vec<f32> = (0..(w * h * 4) as usize)
        .map(|i| (i % 17) as f32 * 0.25)
        .collect();
    let rc = Rc::new(pattern.clone());
    let mut tex = Texture::new(TextureTarget::Tex2D);
    tex.install_rgba32f_topdown_shared(0, 0, w, h, TexFormat::Rgba16F, Rc::clone(&rc));
    assert_eq!(tex.level_dims(0, 0), Some((w, h)));
    assert_eq!(tex.level_format(0, 0), Some(TexFormat::Rgba16F));
    assert_eq!(tex.level_bytes(0, 0), (w * h * 16) as usize);
    assert!(tex.is_float);
    let level = tex.test_level(0, 0).expect("level 0");
    assert!(level.y_flipped());
    let TexelData::F32(level_rc) = &level.data else {
        panic!("expected F32 storage");
    };
    assert!(Rc::ptr_eq(level_rc, &rc));
    assert_eq!(Rc::strong_count(&rc), 2);
    assert_eq!(level_rc.as_slice().as_ptr(), rc.as_slice().as_ptr());
    assert!(tex
        .shared_topdown_f32(0, 0, w, h)
        .is_some_and(|shared| Rc::ptr_eq(shared, &rc)));
    assert!(tex.shared_topdown_f32(0, 0, w + 1, h).is_none());
    assert!(tex.shared_topdown_f32(0, 0, w, h - 1).is_none());

    let mut out = vec![0.0f32; pattern.len()];
    assert!(tex.copy_level_rgba32f_flipped(0, 0, &mut out));
    assert_eq!(out, pattern);

    // Detaching a different allocation is a no-op; detaching the shared `Rc` empties the
    // level while keeping its dimensions, format, and orientation.
    let other = Rc::new(pattern.clone());
    assert!(!tex.detach_shared_f32_level(0, 0, &other));
    assert_eq!(tex.level_bytes(0, 0), (w * h * 16) as usize);
    assert!(tex.detach_shared_f32_level(0, 0, &rc));
    assert_eq!(Rc::strong_count(&rc), 1);
    let level = tex.test_level(0, 0).expect("level 0");
    assert!(level.y_flipped());
    assert_eq!(tex.level_dims(0, 0), Some((w, h)));
    assert_eq!(tex.level_format(0, 0), Some(TexFormat::Rgba16F));
    assert!(matches!(&level.data, TexelData::F32(d) if d.is_empty()));
    assert!(tex.shared_topdown_f32(0, 0, w, h).is_none());
    assert_eq!(tex.level_bytes(0, 0), 0);
    assert_eq!(rc.as_slice(), pattern.as_slice());
}

#[test]
fn generate_mipmaps_clones_shared_f32_level_before_flipping() {
    let (w, h) = (4u32, 2u32);
    let topdown: Vec<f32> = (0..(w * h * 4) as usize).map(|i| i as f32 + 0.5).collect();
    let rc = Rc::new(topdown.clone());
    let mut tex = Texture::new(TextureTarget::Tex2D);
    tex.install_rgba32f_topdown_shared(0, 0, w, h, TexFormat::Rgba32F, Rc::clone(&rc));
    tex.generate_mipmaps();
    assert_eq!(rc.as_slice(), topdown.as_slice());
    assert_eq!(Rc::strong_count(&rc), 1);
    let level0 = tex.test_level(0, 0).expect("level 0");
    assert!(!level0.y_flipped());
    let TexelData::F32(new_rc) = &level0.data else {
        panic!("expected F32 storage");
    };
    assert!(!Rc::ptr_eq(new_rc, &rc));
    let row = w as usize * 4;
    let mut expected = Vec::with_capacity(topdown.len());
    for r in (0..h as usize).rev() {
        expected.extend_from_slice(&topdown[r * row..(r + 1) * row]);
    }
    assert_eq!(new_rc.as_slice(), expected.as_slice());
    assert!(tex.test_level(0, 1).is_some());
}

#[test]
fn upload_rgba32f_flipped_cows_shared_level() {
    let (w, h) = (2u32, 2u32);
    let original: Vec<f32> = (0..(w * h * 4) as usize).map(|i| i as f32).collect();
    let rc = Rc::new(original.clone());
    let mut tex = Texture::new(TextureTarget::Tex2D);
    tex.install_rgba32f_topdown_shared(0, 0, w, h, TexFormat::Rgba32F, Rc::clone(&rc));
    let replacement: Vec<f32> = (0..original.len()).map(|i| i as f32 + 100.0).collect();
    tex.upload_rgba32f_flipped(0, 0, w, h, &replacement);
    assert_eq!(rc.as_slice(), original.as_slice());
    assert_eq!(Rc::strong_count(&rc), 1);
    let level = tex.test_level(0, 0).expect("level 0");
    assert!(!level.y_flipped());
    let TexelData::F32(level_rc) = &level.data else {
        panic!("expected F32 storage");
    };
    assert!(!Rc::ptr_eq(level_rc, &rc));
    let mut out = vec![0.0f32; replacement.len()];
    assert!(tex.copy_level_rgba32f_flipped(0, 0, &mut out));
    assert_eq!(out, replacement);
}
