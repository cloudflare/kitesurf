use super::{
    ASCII_COUNT, ASCII_MAX, ASCII_MIN, AsciiTable, GlyphId, MAX_STUDY_OPS, PAIR_SLOW,
    PairPosFormat2, ascii_index, pair_delta, take_study_op,
};
use harfrust::Font;
use std::cell::Cell;

thread_local! {
    static LEGACY: Cell<bool> = const { Cell::new(false) };
}

pub(super) fn legacy_study() -> bool {
    LEGACY.with(Cell::get)
}

pub(super) fn legacy_ascii_byte_for_glyph(glyphs: &[u16; ASCII_COUNT], gid: GlyphId) -> Option<u8> {
    let target = u16::try_from(gid.to_u32()).ok()?;
    (ASCII_MIN..=ASCII_MAX).find(|&byte| glyphs[ascii_index(byte)] == target)
}

pub(super) fn legacy_collect_pair_pos2(
    inner: &PairPosFormat2<'_>,
    glyphs: &[u16; ASCII_COUNT],
    table: &mut AsciiTable,
    varied: bool,
    ops: &mut usize,
) -> Option<()> {
    let coverage = inner.coverage().ok()?;
    let (class1, class2) = (inner.class_def1().ok()?, inner.class_def2().ok()?);
    let records = inner.class_value_records();
    for first_gid in coverage.iter() {
        take_study_op(ops)?;
        let Some(first) = legacy_ascii_byte_for_glyph(glyphs, first_gid) else {
            continue;
        };
        let c1 = u16::try_from(class1.get(first_gid)).ok()?;
        for second in ASCII_MIN..=ASCII_MAX {
            take_study_op(ops)?;
            let gid = GlyphId::new(u32::from(glyphs[ascii_index(second)]));
            let c2 = u16::try_from(class2.get(gid)).ok()?;
            let Some([r1, r2]) = records.get(c1, c2) else {
                continue;
            };
            match pair_delta(&r1, &r2, varied) {
                Some(delta) => table.add_static_pair(first, second, delta),
                None => table.set_pair(first, second, PAIR_SLOW),
            }
        }
    }
    Some(())
}

#[test]
fn study_op_budget_fails_closed() {
    let mut ops = 1usize;
    assert_eq!(take_study_op(&mut ops), Some(()));
    assert_eq!(take_study_op(&mut ops), None);
    assert_eq!(take_study_op(&mut ops), None);
    const { assert!(MAX_STUDY_OPS > 1) };
}

fn real_font_bytes(name: &str) -> Vec<u8> {
    ["packages/engine/public/fonts/", "../engine/public/fonts/"]
        .iter()
        .find_map(|dir| std::fs::read(format!("{dir}{name}")).ok())
        .unwrap_or_else(|| panic!("test font {name} is missing"))
}

fn without_gpos(mut bytes: Vec<u8>) -> Vec<u8> {
    let pos = bytes.windows(4).position(|w| w == b"GPOS").expect("GPOS");
    bytes[pos..pos + 4].copy_from_slice(b"XXXX");
    bytes
}

fn assert_tables_equal(old: &Option<AsciiTable>, new: &Option<AsciiTable>, name: &str) {
    assert_eq!(old.is_some(), new.is_some(), "{name}: acceptance");
    let (Some(old), Some(new)) = (old, new) else {
        return;
    };
    assert_eq!(old.glyphs, new.glyphs, "{name} glyphs");
    assert_eq!(old.advances, new.advances, "{name} advances");
    assert_eq!(old.slow, new.slow, "{name} slow");
    assert_eq!(old.kern_allocated(), new.kern_allocated(), "{name} kern");
    assert_eq!(old.kerns_across_space(), new.kerns_across_space(), "{name}");
    for first in ASCII_MIN..=ASCII_MAX {
        for second in ASCII_MIN..=ASCII_MAX {
            assert_eq!(old.pair(first, second), new.pair(first, second), "{name}");
        }
    }
}

#[test]
fn ascii_table_matches_legacy_study_for_bundled_fonts() {
    let fonts = [
        "NotoSans.ttf",
        "NotoSans-Italic.ttf",
        "NotoSerif.ttf",
        "NotoSansMono.ttf",
        "Arimo.ttf",
        "Gelasio.ttf",
        "InterVariable.ttf",
    ];
    let raw = real_font_bytes("Arimo.ttf");
    let stripped = ("Arimo-no-GPOS.ttf", without_gpos(raw));
    let cases = fonts
        .into_iter()
        .map(|name| (name, real_font_bytes(name)))
        .chain([stripped]);
    for (name, bytes) in cases {
        let font = Font::new(bytes.clone(), 0).expect("font parses");
        let new = AsciiTable::build(&font, &bytes, 0);
        LEGACY.with(|flag| flag.set(true));
        let old = AsciiTable::build(&font, &bytes, 0);
        LEGACY.with(|flag| flag.set(false));
        assert_tables_equal(&old, &new, name);
        let builds = name != "InterVariable.ttf";
        assert_eq!(new.is_some(), builds, "{name} builds");
        if name == "Gelasio.ttf" {
            assert!(new.as_ref().is_some_and(AsciiTable::kern_allocated));
        }
    }
}
