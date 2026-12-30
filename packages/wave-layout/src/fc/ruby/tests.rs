use super::em_box;
use wave_text::fonts::{FontId, FontRegistry};

fn registry() -> FontRegistry {
    let path = format!(
        "{}/../engine/public/fonts/Arimo.ttf",
        env!("CARGO_MANIFEST_DIR")
    );
    let bytes = std::fs::read(&path)
        .or_else(|_| std::fs::read("packages/engine/public/fonts/Arimo.ttf"))
        .expect("font file");
    let mut fonts = FontRegistry::new();
    fonts
        .register_font_bytes(bytes, Some("Arimo"), Vec::new())
        .expect("font registers");
    fonts
}

#[test]
fn em_box_memo_keeps_other_sizes_and_baselines_apart() {
    let fonts = registry();
    let font = FontId::from_index(0).expect("face");
    let small = em_box(&fonts, font, 16.0, false);
    assert_eq!(small, em_box(&fonts, font, 16.0, false));
    assert_ne!(small, em_box(&fonts, font, 32.0, false));
    assert_ne!(small, em_box(&fonts, font, 16.0, true));
}
