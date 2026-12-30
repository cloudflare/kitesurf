// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Creates the shared font context and registers embedded or fetched fonts for layout and paint.

use std::cell::Cell;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use wasm_bindgen::prelude::wasm_bindgen;

use crate::paint::font_container::{inflate_font_container, FontContainer, MAX_DECOMPRESSED_FONT_BYTES};
use crate::paint::scene_record::{blob_content_hash, font_data_key, fx_hash_u64, remember_blob_hash};
use peniko::Blob;
use wave_layout::sand_style::font_metrics::{
    FontMetrics as _, FontRelativeMetrics as SandFontRelativeMetrics,
    FontRequest as SandFontRequest, WaveFontMetrics,
};
use wave_text::fonts::{
    decode_font_blob, FontFaceDescriptors as WaveFontFaceDescriptors, FontId as WaveFontId,
    FontRegistry as WaveFontRegistry, FontStyle as WaveFontStyle,
    GenericFamily as WaveGenericFamily,
};

thread_local! {
    static UA_FONTS_REGISTERED: Cell<bool> = const { Cell::new(false) };

    static EMOJI_FONT_REGISTERED: Cell<bool> = const { Cell::new(false) };

    static SYMBOL_FONTS_REGISTERED: Cell<bool> = const { Cell::new(false) };

    static SYMBOLS2_FONTS_REGISTERED: Cell<bool> = const { Cell::new(false) };

    static SYMBOL_MATH_REGISTERED: Cell<bool> = const { Cell::new(false) };

    static CJK_FONT_REGISTERED: Cell<bool> = const { Cell::new(false) };

    static UA_FONT_PROFILE: Cell<Option<&'static UaFontProfile>> = const { Cell::new(None) };

    static SHARED_WAVE_FONTS: RefCell<Option<WaveFontRegistry>> = const { RefCell::new(None) };
    static STYLO_FONT_METRICS_USED: Cell<bool> = const { Cell::new(false) };
}

type WaveAuthorKey = (String, u32, u8);

#[derive(Clone, Copy)]
struct StyloFontMetricsEntry {
    x_height: f32,
    cap_height: f32,
    ascent: f32,
    line_height: f32,
    zero_advance: Option<f32>,
    ic_width: Option<f32>,
}

#[derive(Default)]
struct StyloFontMetricsCache {
    generation: Option<u32>,
    by_id: HashMap<WaveFontId, StyloFontMetricsEntry>,
}

// One lazy init and one TLS lookup type for the cold font caches. Hot state stays in its own
// const-initialized cells above.
#[derive(Default)]
struct FontState {
    script_fonts_registered: RefCell<HashSet<&'static str>>,
    font_asset_hashes: RefCell<HashMap<u64, &'static str>>,
    /// UA faces whose hashes are not in `font_asset_hashes` yet, in reverse profile order.
    pending_ua_faces: RefCell<Vec<(WaveFontId, u32, &'static str)>>,
    // Dedupe author FontFace registrations across repeated load() calls so
    // identical faces do not accumulate duplicate faces in the shared registry.
    author_face_keys: RefCell<HashSet<(String, u32, u8, u64)>>,
    wave_path_ids: RefCell<HashMap<&'static str, Vec<(WaveFontId, u32)>>>,
    wave_lazy_paths: RefCell<Vec<String>>,
    wave_author_ids: RefCell<HashMap<(String, u32, u8), Vec<WaveFontId>>>,
    wave_alias_keys: RefCell<HashSet<String>>,
    wave_cjk_chains: RefCell<Vec<&'static str>>,
    wave_emoji_family: RefCell<Option<String>>,
    wave_base_families: RefCell<Vec<String>>,
    wave_mono_family: RefCell<Option<String>>,
    wave_symbol_families: RefCell<[Vec<String>; 3]>,
    wave_script_families: RefCell<HashMap<String, String>>,
    author_lazy: RefCell<Vec<(String, Vec<WaveAuthorKey>)>>,
    stylo_metrics: RefCell<StyloFontMetricsCache>,
    font_url_hashes: RefCell<HashMap<u64, String>>,
    font_engine_key_hashes: RefCell<HashMap<u64, u64>>,
    font_engine_keys: RefCell<HashMap<String, u64>>,
}

thread_local! {
    static FONT_STATE: FontState = FontState::default();
}

fn wave_font_family_name(bytes: &[u8], face_index: u32) -> Option<String> {
    use skrifa::string::StringId;
    use skrifa::MetadataProvider;
    let font = skrifa::FontRef::from_index(bytes, face_index).ok()?;
    font.localized_strings(StringId::FAMILY_NAME)
        .english_or_first()
        .map(|name| name.to_string())
}

fn record_wave_path_ids(reg: &WaveFontRegistry, path: &'static str, ids: &[WaveFontId]) {
    let entries: Vec<(WaveFontId, u32)> = ids
        .iter()
        .filter_map(|id| reg.font_blob(*id).map(|(_, face_index)| (*id, face_index)))
        .collect();
    if entries.is_empty() {
        return;
    }
    FONT_STATE.with(|s| {
        s.wave_path_ids
            .borrow_mut()
            .entry(path)
            .or_default()
            .extend(entries);
    });
}

fn note_wave_lazy_path(path: &'static str) {
    FONT_STATE.with(|s| {
        let mut paths = s.wave_lazy_paths.borrow_mut();
        if !paths.iter().any(|existing| existing == path) {
            paths.push(path.to_string());
        }
    });
}

fn is_lazy_shaping(bytes: &[u8]) -> bool {
    font_mode() == FontMode::Lazy && !has_outline_tables(bytes)
}

#[cfg(test)]
fn reset_shared_wave_fonts() {
    SHARED_WAVE_FONTS.with(|cell| *cell.borrow_mut() = Some(WaveFontRegistry::new()));
    wave_dom::sand_driver::set_sand_font_metrics_hook(sand_font_metrics);
    FONT_STATE.with(|s| {
        s.wave_path_ids.borrow_mut().clear();
        s.wave_lazy_paths.borrow_mut().clear();
        s.wave_author_ids.borrow_mut().clear();
        s.wave_alias_keys.borrow_mut().clear();
        s.wave_cjk_chains.borrow_mut().clear();
        *s.wave_emoji_family.borrow_mut() = None;
        s.wave_base_families.borrow_mut().clear();
        *s.wave_mono_family.borrow_mut() = None;
        for slot in s.wave_symbol_families.borrow_mut().iter_mut() {
            slot.clear();
        }
        s.wave_script_families.borrow_mut().clear();
        s.author_lazy.borrow_mut().clear();
        s.author_face_keys.borrow_mut().clear();
        s.pending_ua_faces.borrow_mut().clear();
        s.script_fonts_registered.borrow_mut().clear();
        *s.stylo_metrics.borrow_mut() = StyloFontMetricsCache::default();
    });
    UA_FONTS_REGISTERED.with(|cell| cell.set(false));
    EMOJI_FONT_REGISTERED.with(|cell| cell.set(false));
    SYMBOL_FONTS_REGISTERED.with(|cell| cell.set(false));
    SYMBOLS2_FONTS_REGISTERED.with(|cell| cell.set(false));
    SYMBOL_MATH_REGISTERED.with(|cell| cell.set(false));
    CJK_FONT_REGISTERED.with(|cell| cell.set(false));
    UA_FONT_PROFILE.with(|cell| cell.set(None));
    STYLO_FONT_METRICS_USED.with(|cell| cell.set(false));
}

fn ensure_wave_fonts_initialized() {
    SHARED_WAVE_FONTS.with(|cell| {
        if cell.borrow().is_none() {
            *cell.borrow_mut() = Some(build_initial_wave_fonts());
        }
    });
}

fn build_initial_wave_fonts() -> WaveFontRegistry {
    #[cfg_attr(not(test), allow(unused_mut))]
    let mut reg = WaveFontRegistry::new();
    #[cfg(test)]
    populate_test_wave_fonts(&mut reg);
    wave_dom::sand_driver::set_sand_font_metrics_hook(sand_font_metrics);
    reg
}

#[cfg(test)]
fn populate_test_wave_fonts(reg: &mut WaveFontRegistry) {
    let faces: [(&[u8], &str); 6] = [
        (NOTO_SANS_TEST_BYTES, "Noto Sans"),
        (NOTO_SANS_ITALIC_TEST_BYTES, "Noto Sans"),
        (NOTO_SERIF_TEST_BYTES, "Noto Serif"),
        (NOTO_SANS_MONO_TEST_BYTES, "Noto Sans Mono"),
        (NOTO_SANS_SYMBOLS_TEST_BYTES, "Noto Sans Symbols"),
        (NOTO_SANS_SYMBOLS2_TEST_BYTES, "Noto Sans Symbols 2"),
    ];
    let mut names: Vec<String> = Vec::new();
    for (bytes, fallback_name) in faces {
        let name = wave_font_family_name(bytes, 0).unwrap_or_else(|| fallback_name.to_string());
        if reg
            .register_font_bytes(bytes.to_vec(), None, Vec::new())
            .is_ok()
        {
            names.push(name);
        }
    }
    let sans = "Noto Sans";
    let serif = "Noto Serif";
    let mono = "Noto Sans Mono";
    for (generic, family) in [
        (WaveGenericFamily::SansSerif, sans),
        (WaveGenericFamily::SystemUi, sans),
        (WaveGenericFamily::Serif, serif),
        (WaveGenericFamily::Monospace, mono),
        (WaveGenericFamily::Cursive, sans),
        (WaveGenericFamily::Fantasy, sans),
        (WaveGenericFamily::Emoji, sans),
    ] {
        reg.set_generic_family(generic, family);
    }
    let mut base: Vec<String> = Vec::new();
    for name in [
        sans,
        serif,
        mono,
        "Noto Sans Symbols",
        "Noto Sans Symbols 2",
    ] {
        push_family_unique(&mut base, name);
    }
    FONT_STATE.with(|s| *s.wave_base_families.borrow_mut() = base.clone());
    let refs: Vec<&str> = base.iter().map(String::as_str).collect();
    reg.set_fallback_families(&refs);
}

#[inline(never)]
fn wave_mirror_face(
    bytes: Vec<u8>,
    desc: Option<WaveFontFaceDescriptors>,
    path: &'static str,
    trust_box: bool,
    need_family: bool,
) -> (Vec<WaveFontId>, Option<String>) {
    let family = if need_family && desc.is_none() {
        wave_font_family_name(&bytes, 0)
    } else {
        None
    };
    let lazy = is_lazy_shaping(&bytes);
    let ids = with_wave_font_registry_mut(|reg| {
        let result = match desc {
            Some(desc) => reg.register_font_with_descriptors(bytes, desc),
            None => reg.register_font_bytes(bytes, None, Vec::new()),
        };
        let ids = result.unwrap_or_default();
        if !ids.is_empty() {
            record_wave_path_ids(reg, path, &ids);
            // Only the files that ship with the engine have a path, and none of these has pictures.
            if trust_box {
                ids.iter().for_each(|&id| reg.trust_font_box(id));
            }
        }
        ids
    });
    if lazy && !ids.is_empty() {
        note_wave_lazy_path(path);
    }
    (ids, family)
}

fn wave_mirror_auto(bytes: Vec<u8>, path: &'static str) -> (Vec<WaveFontId>, Option<String>) {
    wave_mirror_face(bytes, None, path, true, true)
}

fn wave_add_alias(alias: &str, target: &str) {
    FONT_STATE.with(|s| {
        s.wave_alias_keys
            .borrow_mut()
            .insert(alias.to_ascii_lowercase());
    });
    with_wave_font_registry_mut(|reg| reg.register_family_alias(alias, target));
}

fn wave_set_script_fallbacks(script: &str, families: &[&str]) {
    with_wave_font_registry_mut(|reg| reg.set_script_fallbacks(script, families));
}

fn wave_set_generic(generic: WaveGenericFamily, family: &str) {
    with_wave_font_registry_mut(|reg| reg.set_generic_family(generic, family));
}

#[inline(never)]
fn wave_register_ua_family(
    bytes: &mut [Vec<u8>],
    paths: &[&'static str],
    aliases: &[&'static str],
) -> Option<String> {
    let first = bytes.first().zip(paths.first())?;
    if first.0.is_empty() || first.1.is_empty() {
        return None;
    }
    let mut family_name: Option<String> = None;
    for (slot, path) in bytes.iter_mut().zip(paths.iter().copied()) {
        if slot.is_empty() || path.is_empty() {
            continue;
        }
        let need_family = family_name.is_none();
        let (ids, name) = wave_mirror_face(std::mem::take(slot), None, path, true, need_family);
        if !ids.is_empty() && family_name.is_none() {
            family_name = name;
        }
    }
    let family_name = family_name?;
    for alias in aliases {
        wave_add_alias(alias, &family_name);
    }
    Some(family_name)
}

fn push_family_unique(families: &mut Vec<String>, name: &str) {
    if !name.is_empty()
        && !families
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(name))
    {
        families.push(name.to_string());
    }
}

fn fallback_families() -> Vec<String> {
    let mut families = Vec::new();
    FONT_STATE.with(|s| {
        for slot in s.wave_symbol_families.borrow().iter() {
            for name in slot {
                push_family_unique(&mut families, name);
            }
        }
        for name in s.wave_base_families.borrow().iter() {
            push_family_unique(&mut families, name);
        }
        if let Some(name) = s.wave_script_families.borrow().get("Latn") {
            push_family_unique(&mut families, name);
        }
        if let Some(name) = s.wave_emoji_family.borrow().as_deref() {
            push_family_unique(&mut families, name);
        }
        if let Some(name) = s
            .wave_cjk_chains
            .borrow()
            .iter()
            .copied()
            .find(|name| *name == "Kitesurf CJK SC")
        {
            push_family_unique(&mut families, name);
        }
        // The monospace face also has symbols and fullwidth marks, at its own grid widths.
        if let Some(name) = s.wave_mono_family.borrow().as_deref() {
            push_family_unique(&mut families, name);
        }
    });
    families
}

fn wave_rebuild_fallback_families() {
    let families = fallback_families();
    let refs: Vec<&str> = families.iter().map(String::as_str).collect();
    with_wave_font_registry_mut(|reg| reg.set_fallback_families(&refs));
}

#[inline(never)]
fn wave_populate_ua_fonts(mut faces: UaFontBytes, profile: &UaFontProfile) {
    let sans = wave_register_ua_family(&mut faces.sans, &profile.sans, profile.sans_aliases);
    let system =
        wave_register_ua_family(&mut faces.system, &profile.system, profile.system_aliases);
    let serif = wave_register_ua_family(&mut faces.serif, &profile.serif, profile.serif_aliases);
    wave_register_ua_family(
        &mut faces.georgia,
        &profile.georgia,
        profile.georgia_aliases,
    );
    let mono = wave_register_ua_family(&mut [faces.mono], &[MONO_PATH], &[]);
    let Some(sans) = sans else { return };
    let system = system.unwrap_or_else(|| sans.clone());
    let serif = serif.unwrap_or_else(|| sans.clone());
    let mono = mono.unwrap_or_else(|| sans.clone());
    let emoji = FONT_STATE
        .with(|s| s.wave_emoji_family.borrow().clone())
        .unwrap_or_else(|| sans.clone());
    let mut base: Vec<String> = Vec::new();
    for name in [&sans, &system, &serif] {
        push_family_unique(&mut base, name);
    }
    FONT_STATE.with(|s| {
        *s.wave_base_families.borrow_mut() = base;
        *s.wave_mono_family.borrow_mut() = Some(mono.clone());
    });
    let families = fallback_families();
    let refs: Vec<&str> = families.iter().map(String::as_str).collect();
    with_wave_font_registry_mut(|reg| {
        for (generic, family) in [
            (WaveGenericFamily::SansSerif, sans.as_str()),
            (WaveGenericFamily::SystemUi, system.as_str()),
            (WaveGenericFamily::Serif, serif.as_str()),
            (WaveGenericFamily::Monospace, mono.as_str()),
            (WaveGenericFamily::Cursive, sans.as_str()),
            (WaveGenericFamily::Fantasy, sans.as_str()),
            (WaveGenericFamily::Emoji, emoji.as_str()),
        ] {
            reg.set_generic_family(generic, family);
        }
        reg.set_fallback_families(&refs);
    });
}

fn wave_rebuild_cjk_script_fallbacks() {
    let (sc, jp, tc, hang_family) = FONT_STATE.with(|s| {
        let chains = s.wave_cjk_chains.borrow();
        let find = |name: &str| chains.iter().copied().find(|chain| *chain == name);
        let sc = find("Kitesurf CJK SC");
        let jp = find("Kitesurf CJK JP");
        let tc = find("Kitesurf CJK TC");
        let hang_family = s.wave_script_families.borrow().get("Hang").cloned();
        (sc, jp, tc, hang_family)
    });
    let families = fallback_families();
    let refs: Vec<&str> = families.iter().map(String::as_str).collect();
    with_wave_font_registry_mut(|reg| {
        if let Some(first) = sc.or(jp).or(tc) {
            reg.set_script_fallbacks("Hani", &[first]);
        }
        if let Some(jp) = jp {
            reg.set_script_fallbacks_for_language("Hani", "ja", &[jp]);
        }
        if let Some(tc) = tc {
            for language in ["zh-tw", "zh-hk", "zh-mo", "zh-hant"] {
                reg.set_script_fallbacks_for_language("Hani", language, &[tc]);
            }
        }
        let mut kana = [""; 2];
        let mut kana_len = 0;
        for family in [jp, sc].into_iter().flatten() {
            kana[kana_len] = family;
            kana_len += 1;
        }
        if kana_len > 0 {
            reg.set_script_fallbacks("Hira", &kana[..kana_len]);
            reg.set_script_fallbacks("Kana", &kana[..kana_len]);
        }
        let mut hang = [""; 2];
        let mut hang_len = 0;
        for family in [hang_family.as_deref(), sc].into_iter().flatten() {
            hang[hang_len] = family;
            hang_len += 1;
        }
        if hang_len > 0 {
            reg.set_script_fallbacks("Hang", &hang[..hang_len]);
        }
        reg.set_fallback_families(&refs);
    });
}

fn wave_mirror_cjk_region(bytes: Vec<u8>, region: CjkRegion) -> bool {
    let chain_name = region.chain_name();
    let desc = WaveFontFaceDescriptors {
        family: Some(chain_name.to_string()),
        ..WaveFontFaceDescriptors::default()
    };
    let (ids, _) = wave_mirror_face(bytes, Some(desc), region.path(), true, false);
    if ids.is_empty() {
        return false;
    }
    for alias in region.aliases() {
        wave_add_alias(alias, chain_name);
    }
    FONT_STATE.with(|s| {
        let mut chains = s.wave_cjk_chains.borrow_mut();
        if !chains.contains(&chain_name) {
            chains.push(chain_name);
        }
    });
    wave_rebuild_cjk_script_fallbacks();
    true
}

fn wave_mirror_emoji(bytes: Vec<u8>, aliases: &[&str]) -> bool {
    let chain_name = "Kitesurf Emoji";
    let desc = WaveFontFaceDescriptors {
        family: Some(chain_name.to_string()),
        ..WaveFontFaceDescriptors::default()
    };
    let (ids, _) = wave_mirror_face(
        bytes,
        Some(desc),
        "/fonts/noto-color-emoji.woff2",
        false,
        false,
    );
    if ids.is_empty() {
        return false;
    }
    for alias in aliases {
        if *alias != chain_name {
            wave_add_alias(alias, chain_name);
        }
    }
    wave_set_generic(WaveGenericFamily::Emoji, chain_name);
    FONT_STATE.with(|s| *s.wave_emoji_family.borrow_mut() = Some(chain_name.to_string()));
    wave_rebuild_fallback_families();
    true
}

fn wave_mirror_symbol_face(bytes: Vec<u8>, face: SymbolFace) {
    let (ids, family) = wave_mirror_auto(bytes, face.path());
    if ids.is_empty() {
        return;
    }
    let Some(family) = family else { return };
    FONT_STATE.with(|s| {
        s.wave_symbol_families.borrow_mut()[face as usize] = vec![family];
    });
    wave_rebuild_fallback_families();
}

fn wave_mirror_script_font(bytes: Vec<u8>, script_tag: &str, path: &'static str, latin: bool) {
    let (ids, family) = wave_mirror_auto(bytes, path);
    if ids.is_empty() {
        return;
    }
    let Some(family) = family else { return };
    FONT_STATE.with(|s| {
        s.wave_script_families
            .borrow_mut()
            .insert(script_tag.to_string(), family.clone());
    });
    if latin {
        wave_set_script_fallbacks("Latn", &[family.as_str()]);
        wave_rebuild_fallback_families();
    } else if script_tag == "Hang" {
        wave_rebuild_cjk_script_fallbacks();
    } else {
        wave_set_script_fallbacks(script_tag, &[family.as_str()]);
    }
}

fn wave_style_from_str(style: &str) -> (WaveFontStyle, u8) {
    match style {
        "italic" => (WaveFontStyle::Italic, 1u8),
        "oblique" => (WaveFontStyle::Oblique(14.0), 2u8),
        _ => (WaveFontStyle::Normal, 0u8),
    }
}

fn wave_style_enum_tag(style: WaveFontStyle) -> u8 {
    match style {
        WaveFontStyle::Normal => 0,
        WaveFontStyle::Italic => 1,
        WaveFontStyle::Oblique(_) => 2,
    }
}

fn record_author_ids(key: WaveAuthorKey, ids: Vec<WaveFontId>) {
    FONT_STATE.with(|s| {
        s.wave_author_ids
            .borrow_mut()
            .entry(key)
            .or_default()
            .extend(ids);
    });
}

fn wave_mirror_author_face(family: &str, weight: f32, style: &str, bytes: Vec<u8>) -> bool {
    let (wave_style, style_tag) = wave_style_from_str(style);
    let desc = WaveFontFaceDescriptors {
        family: Some(family.to_string()),
        weight_min: Some(weight),
        weight_max: Some(weight),
        style: Some(wave_style),
        stretch: Some(100.0),
        unicode_ranges: Vec::new(),
    };
    let family_lower = family.to_ascii_lowercase();
    let is_alias = FONT_STATE.with(|s| s.wave_alias_keys.borrow().contains(&family_lower));
    let result = with_wave_font_registry_mut(|reg| {
        let result = reg.register_font_with_descriptors(bytes, desc);
        if result.is_ok() && is_alias {
            reg.register_family_alias(family, family);
        }
        result
    });
    let Ok(ids) = result else {
        return false;
    };
    record_author_ids((family_lower, weight.to_bits(), style_tag), ids);
    true
}

fn wave_replace_author_face(key: &(String, u32, u8), full: &Blob<u8>) {
    let ids = FONT_STATE.with(|s| s.wave_author_ids.borrow().get(key).cloned());
    let Some(ids) = ids else { return };
    with_wave_font_registry_mut(|reg| {
        for id in ids {
            let face_index = reg.font_blob(id).map_or(0, |(_, index)| index);
            reg.replace_font_blob(id, full.clone(), face_index);
        }
    });
}

fn wave_upgrade_path(path: &str, full_bytes: Vec<u8>) -> bool {
    let Ok(full) = decode_font_blob(full_bytes) else {
        return false;
    };
    if !has_outline_tables(full.data()) {
        return false;
    }
    let Some((static_path, entries)) = FONT_STATE.with(|s| {
        let map = s.wave_path_ids.borrow();
        map.get_key_value(path)
            .map(|(key, ids)| (*key, ids.clone()))
    }) else {
        return false;
    };
    if entries.is_empty() {
        return false;
    }
    note_font_asset(full.data(), static_path);
    let upgraded = with_wave_font_registry_mut(|reg| {
        let mut any = false;
        for (id, face_index) in entries {
            any |= reg.replace_font_blob(id, full.clone(), face_index);
        }
        any
    });
    if upgraded {
        FONT_STATE.with(|s| {
            s.wave_lazy_paths
                .borrow_mut()
                .retain(|pending| pending != path);
        });
    }
    upgraded
}

/// Real metrics for Stylo font-relative units and `font-size-adjust: from-font`.
pub(crate) fn stylo_font_metrics(
    font: &style::properties::style_structs::Font,
    base_size: style::values::computed::CSSPixelLength,
    _flags: style::values::specified::font::QueryFontMetricsFlags,
) -> Option<style::font_metrics::FontMetrics> {
    use style::values::computed::font::{
        FontStyle as StyloFontStyle, GenericFontFamily, SingleFontFamily,
    };
    STYLO_FONT_METRICS_USED.with(|used| used.set(true));
    let px = base_size.px();
    let mut families: Vec<String> = Vec::new();
    let mut generic = WaveGenericFamily::Serif;
    let mut has_generic = false;
    for single in font.font_family.families.iter() {
        match single {
            SingleFontFamily::FamilyName(name) => families.push(name.name.to_string()),
            SingleFontFamily::Generic(g) => {
                let mapped = match g {
                    GenericFontFamily::Monospace => WaveGenericFamily::Monospace,
                    GenericFontFamily::SansSerif => WaveGenericFamily::SansSerif,
                    GenericFontFamily::Cursive => WaveGenericFamily::Cursive,
                    GenericFontFamily::Fantasy => WaveGenericFamily::Fantasy,
                    GenericFontFamily::SystemUi => WaveGenericFamily::SystemUi,
                    _ => WaveGenericFamily::Serif,
                };
                if !has_generic {
                    generic = mapped;
                    has_generic = true;
                }
            }
        }
    }
    let refs: Vec<&str> = families.iter().map(String::as_str).collect();
    let weight = font.font_weight.value();
    let style = if font.font_style == StyloFontStyle::ITALIC {
        WaveFontStyle::Italic
    } else {
        match font.font_style.oblique_degrees() {
            0.0 => WaveFontStyle::Normal,
            degrees => WaveFontStyle::Oblique(degrees),
        }
    };
    with_wave_font_registry(|registry| {
        let id = registry.resolve(&refs, generic, weight, style, Some('0'))?;
        let entry = cached_stylo_font_metrics(registry, id)?;
        let length = |value: f32| style::values::computed::Length::new(value);
        let advance = |ratio: Option<f32>| ratio.map(|ratio| length(ratio * px));
        Some(style::font_metrics::FontMetrics {
            x_height: Some(length(entry.x_height * px)),
            zero_advance_measure: advance(entry.zero_advance),
            cap_height: Some(length(entry.cap_height * px)),
            ic_width: advance(entry.ic_width),
            ascent: length(entry.ascent * px),
            line_height: Some(length(entry.line_height * px)),
            script_percent_scale_down: None,
            script_script_percent_scale_down: None,
        })
    })
}

fn cached_stylo_font_metrics(
    registry: &WaveFontRegistry,
    id: WaveFontId,
) -> Option<StyloFontMetricsEntry> {
    let generation = registry.generation();
    let cached = FONT_STATE.with(|s| {
        let mut cache = s.stylo_metrics.borrow_mut();
        if cache.generation != Some(generation) {
            cache.generation = Some(generation);
            cache.by_id.clear();
        }
        cache.by_id.get(&id).copied()
    });
    if cached.is_some() {
        return cached;
    }
    let metrics = registry.metrics(id, 1.0)?;
    let entry = StyloFontMetricsEntry {
        x_height: metrics.x_height,
        cap_height: metrics.cap_height,
        ascent: metrics.ascent,
        line_height: metrics.ascent + metrics.descent + metrics.line_gap,
        zero_advance: registry.char_advance_per_em(id, '0'),
        ic_width: registry.char_advance_per_em(id, '水'),
    };
    FONT_STATE.with(|s| {
        s.stylo_metrics.borrow_mut().by_id.insert(id, entry);
    });
    Some(entry)
}

/// Real metrics for Sand font-relative units from the shared Wave font registry.
fn sand_font_metrics(font: SandFontRequest<'_>) -> SandFontRelativeMetrics {
    with_wave_font_registry(|registry| WaveFontMetrics::new(registry).relative_metrics(font))
}

/// Whether Stylo or Sand queried font metrics since the last call, clearing both flags.
pub(crate) fn take_stylo_font_metrics_used() -> bool {
    let stylo = STYLO_FONT_METRICS_USED.with(|used| used.replace(false));
    wave_layout::sand_style::font_metrics::take_any_font_metrics_used(|| stylo)
}

/// Current generation of the shared font registry.
pub(crate) fn stylo_font_metrics_generation() -> u32 {
    with_wave_font_registry(|registry| registry.generation())
}

/// Borrow the shared wave font registry, initializing it with test fonts in tests.
pub(crate) fn with_wave_font_registry<R>(
    f: impl FnOnce(&wave_text::fonts::FontRegistry) -> R,
) -> R {
    ensure_wave_fonts_initialized();
    SHARED_WAVE_FONTS.with(|cell| {
        let borrow = cell.borrow();
        f(borrow.as_ref().expect("wave font registry"))
    })
}

/// Mutably borrow the shared registry. Documents hold clones of it, so each sees a change only
/// after it takes a new clone with [`clone_wave_font_registry`].
pub(crate) fn with_wave_font_registry_mut<R>(
    f: impl FnOnce(&mut wave_text::fonts::FontRegistry) -> R,
) -> R {
    ensure_wave_fonts_initialized();
    SHARED_WAVE_FONTS.with(|cell| {
        let mut borrow = cell.borrow_mut();
        f(borrow.as_mut().expect("wave font registry"))
    })
}

/// Register one delivered font face in the document registry and the shared registry.
pub(crate) fn register_delivered_font(
    doc_fonts: &mut WaveFontRegistry,
    family: &str,
    bytes: Vec<u8>,
    descriptors: Option<WaveFontFaceDescriptors>,
) -> bool {
    let Ok(blob) = decode_font_blob(bytes) else {
        return false;
    };
    let desc = descriptors.unwrap_or_else(|| WaveFontFaceDescriptors {
        family: Some(family.to_string()),
        ..WaveFontFaceDescriptors::default()
    });
    let family_lower = family.to_ascii_lowercase();
    let weight = desc.weight_min.unwrap_or(400.0);
    let style_tag = wave_style_enum_tag(desc.style.unwrap_or(WaveFontStyle::Normal));
    let is_alias = FONT_STATE.with(|s| s.wave_alias_keys.borrow().contains(&family_lower));
    let shared = with_wave_font_registry_mut(|reg| {
        let result = reg.register_font_blob(blob.clone(), desc.clone());
        if result.is_ok() && is_alias {
            reg.register_family_alias(family, family);
        }
        result
    });
    if let Ok(ids) = shared {
        record_author_ids((family_lower, weight.to_bits(), style_tag), ids);
    }
    let doc_ok = doc_fonts.register_font_blob(blob, desc).is_ok();
    if doc_ok && is_alias {
        doc_fonts.register_family_alias(family, family);
    }
    doc_ok
}

/// Return a document's own clone of the shared registry. Both hold the same font bytes, because
/// wasm memory never shrinks and a copy per document would raise its peak for good.
#[allow(dead_code)]
pub(crate) fn clone_wave_font_registry() -> wave_text::fonts::FontRegistry {
    with_wave_font_registry(|registry| registry.clone())
}

const SFNT_HEADER_BYTES: usize = 12;
const SFNT_TABLE_RECORD_BYTES: usize = 16;

fn sfnt_num_tables(bytes: &[u8]) -> Option<usize> {
    if bytes.len() < SFNT_HEADER_BYTES {
        return None;
    }
    let sfnt_version = &bytes[0..4];
    if sfnt_version != [0x00, 0x01, 0x00, 0x00] && sfnt_version != b"OTTO" {
        return None;
    }
    let num_tables = u16::from_be_bytes([bytes[4], bytes[5]]) as usize;
    if SFNT_HEADER_BYTES + num_tables * SFNT_TABLE_RECORD_BYTES > bytes.len() {
        return None;
    }
    Some(num_tables)
}

pub(crate) fn strip_sfnt_tables(bytes: &[u8], drop: &[[u8; 4]]) -> Option<Vec<u8>> {
    let num_tables = sfnt_num_tables(bytes)?;
    let sfnt_version = &bytes[0..4];
    struct Entry {
        tag: [u8; 4],
        checksum: [u8; 4],
        data: std::ops::Range<usize>,
    }
    let mut kept: Vec<Entry> = Vec::with_capacity(num_tables);
    for record in bytes[SFNT_HEADER_BYTES..]
        .chunks_exact(SFNT_TABLE_RECORD_BYTES)
        .take(num_tables)
    {
        let tag = [record[0], record[1], record[2], record[3]];
        let checksum = [record[4], record[5], record[6], record[7]];
        let off = u32::from_be_bytes([record[8], record[9], record[10], record[11]]) as usize;
        let len = u32::from_be_bytes([record[12], record[13], record[14], record[15]]) as usize;
        // usize is 32 bits on wasm32, so an unchecked sum can wrap past the bound.
        let end = off.checked_add(len).filter(|&end| end <= bytes.len())?;
        if drop.contains(&tag) {
            continue;
        }
        kept.push(Entry {
            tag,
            checksum,
            data: off..end,
        });
    }
    if kept.is_empty() || kept.len() == num_tables {
        return None;
    }
    let n = kept.len();
    let n_records = u16::try_from(n * SFNT_TABLE_RECORD_BYTES).ok()?;
    let entry_selector = n.ilog2().saturating_sub(1) as u16;
    let search_range = 16u16 << entry_selector;
    let range_shift = n_records - search_range;

    let max_output = bytes.len().checked_add(n.checked_mul(3)?)?;
    let mut output_size = SFNT_HEADER_BYTES.checked_add(n.checked_mul(SFNT_TABLE_RECORD_BYTES)?)?;
    for entry in &kept {
        let padded = entry.data.len().checked_add(3)? & !3;
        output_size = output_size.checked_add(padded)?;
        if output_size > max_output {
            return None;
        }
    }
    let mut out = Vec::with_capacity(output_size);
    out.extend_from_slice(sfnt_version);
    out.extend_from_slice(&(n as u16).to_be_bytes());
    out.extend_from_slice(&search_range.to_be_bytes());
    out.extend_from_slice(&entry_selector.to_be_bytes());
    out.extend_from_slice(&range_shift.to_be_bytes());
    let mut offset = SFNT_HEADER_BYTES + n * SFNT_TABLE_RECORD_BYTES;
    for e in &kept {
        out.extend_from_slice(&e.tag);
        out.extend_from_slice(&e.checksum);
        out.extend_from_slice(&(offset as u32).to_be_bytes());
        out.extend_from_slice(&(e.data.len() as u32).to_be_bytes());
        offset += (e.data.len() + 3) & !3;
    }
    for e in &kept {
        out.extend_from_slice(&bytes[e.data.clone()]);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }
    Some(out)
}

pub(crate) const EMOJI_STRIP_TABLES: [[u8; 4]; 8] = [
    *b"CBDT", *b"CBLC", *b"COLR", *b"CPAL", *b"sbix", *b"SVG ", *b"glyf", *b"loca",
];

pub(crate) const OUTLINE_STRIP_TABLES: [[u8; 4]; 5] =
    [*b"CFF ", *b"CFF2", *b"VORG", *b"glyf", *b"loca"];

const OUTLINE_STRIP_TABLES_WITH_GVAR: [[u8; 4]; 6] =
    [*b"CFF ", *b"CFF2", *b"VORG", *b"glyf", *b"loca", *b"gvar"];

fn sfnt_has_table(bytes: &[u8], tag: &[u8; 4]) -> bool {
    let Some(num_tables) = sfnt_num_tables(bytes) else {
        return false;
    };
    bytes[SFNT_HEADER_BYTES..]
        .chunks_exact(SFNT_TABLE_RECORD_BYTES)
        .take(num_tables)
        .any(|record| record[..4] == tag[..])
}

pub(crate) fn has_outline_tables(bytes: &[u8]) -> bool {
    sfnt_has_table(bytes, b"glyf")
        || sfnt_has_table(bytes, b"CFF ")
        || sfnt_has_table(bytes, b"CFF2")
}

pub(crate) fn strip_outline_tables(bytes: &[u8]) -> Option<Vec<u8>> {
    if sfnt_has_table(bytes, b"gvar") && sfnt_has_table(bytes, b"HVAR") {
        strip_sfnt_tables(bytes, &OUTLINE_STRIP_TABLES_WITH_GVAR)
    } else {
        strip_sfnt_tables(bytes, &OUTLINE_STRIP_TABLES)
    }
}

#[wasm_bindgen(js_name = "stripFontForShaping")]
pub fn strip_font_for_shaping(bytes: Vec<u8>) -> Option<Vec<u8>> {
    let sfnt: Vec<u8> = match inflate_font_container(&bytes) {
        FontContainer::Sfnt => bytes,
        FontContainer::Inflated(sfnt) => sfnt,
        FontContainer::Refused => return None,
    };
    if sfnt.len() > MAX_DECOMPRESSED_FONT_BYTES as usize {
        return None;
    }
    if !sfnt_has_table(&sfnt, b"head") {
        return None;
    }
    let drop = shaping_strip_tables(&sfnt);
    if !drop.iter().any(|tag| sfnt_has_table(&sfnt, tag)) {
        return Some(sfnt);
    }
    strip_sfnt_tables(&sfnt, &drop)
}

fn shaping_strip_tables(sfnt: &[u8]) -> Vec<[u8; 4]> {
    let mut drop = OUTLINE_STRIP_TABLES.to_vec();
    if sfnt_has_table(sfnt, b"gvar") && sfnt_has_table(sfnt, b"HVAR") {
        drop.push(*b"gvar");
    }
    for tag in EMOJI_STRIP_TABLES {
        if !drop.contains(&tag) {
            drop.push(tag);
        }
    }
    drop
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum FontMode {
    Full,
    PixelFree,
    Lazy,
}

thread_local! {
    static FONT_MODE: Cell<FontMode> = const { Cell::new(FontMode::Full) };
}

pub(crate) fn font_mode() -> FontMode {
    FONT_MODE.with(|m| m.get())
}

pub(crate) fn set_font_mode(mode: FontMode) {
    FONT_MODE.with(|m| m.set(mode));
}

/// Pixel-free sessions: no pixel ever leaves the connection, so
/// glyph outlines are dead weight. Distinct from renderer_mode().
#[wasm_bindgen(js_name = "setPixelFreeSession")]
pub fn set_pixel_free_session(enabled: bool) {
    set_font_mode(if enabled {
        FontMode::PixelFree
    } else {
        FontMode::Full
    });
}

/// Lazy paint sessions: shaping-only faces until the first in-isolate
/// outline consumer (canvas text, svg <text>, printToPDF) upgrades.
#[wasm_bindgen(js_name = "setFontShapingLazy")]
pub fn set_font_shaping_lazy(enabled: bool) {
    set_font_mode(if enabled {
        FontMode::Lazy
    } else {
        FontMode::Full
    });
}

#[inline(never)]
fn maybe_strip_for_session(bytes: Vec<u8>) -> Vec<u8> {
    if font_mode() == FontMode::Full {
        return bytes;
    }
    strip_outline_tables(&bytes).unwrap_or(bytes)
}

pub(crate) fn strip_fetched_font_for_session(
    bytes: Vec<u8>,
    url: &str,
    engine_key: u64,
) -> Vec<u8> {
    let key = if engine_key == 0 {
        None
    } else {
        remember_engine_key(url, engine_key);
        Some(engine_key)
    };
    match font_mode() {
        FontMode::Full => bytes,
        FontMode::PixelFree => strip_fetched_font(bytes),
        FontMode::Lazy => {
            let out = strip_fetched_font(bytes);
            if is_plain_sfnt(&out) && !has_outline_tables(&out) {
                note_font_source(&out, Some(url), key);
            }
            out
        }
    }
}

fn blob_key(bytes: &[u8]) -> u64 {
    font_data_key(fx_hash_u64(bytes), 0)
}

fn note_font_source(bytes: &[u8], url: Option<&str>, engine_key: Option<u64>) {
    let h = blob_key(bytes);
    FONT_STATE.with(|s| {
        if let Some(url) = url {
            s.font_url_hashes.borrow_mut().insert(h, url.to_string());
        }
        if let Some(key) = engine_key {
            s.font_engine_key_hashes.borrow_mut().insert(h, key);
        }
    });
}

pub(crate) fn font_engine_key_for_hash(hash: u64) -> Option<String> {
    FONT_STATE.with(|s| {
        s.font_engine_key_hashes
            .borrow()
            .get(&hash)
            .map(u64::to_string)
    })
}

fn remember_engine_key(url: &str, key: u64) {
    FONT_STATE.with(|s| {
        s.font_engine_keys.borrow_mut().insert(url.to_string(), key);
    });
}

fn engine_key_for_url(url: &str) -> Option<u64> {
    FONT_STATE.with(|s| s.font_engine_keys.borrow().get(url).copied())
}

pub(crate) fn font_url_for_hash(hash: u64) -> Option<String> {
    FONT_STATE.with(|s| s.font_url_hashes.borrow().get(&hash).cloned())
}

fn wave_style_tag(style: &str) -> u8 {
    wave_style_from_str(style).1
}

fn note_author_lazy_face(url: &str, key: WaveAuthorKey) {
    FONT_STATE.with(|s| {
        let mut stash = s.author_lazy.borrow_mut();
        if let Some((_, keys)) = stash.iter_mut().find(|(u, _)| u == url) {
            if !keys.contains(&key) {
                keys.push(key);
            }
            return;
        }
        stash.push((url.to_string(), vec![key]));
    });
}

/// Record an author face delivered in Lazy mode so JS can upgrade it later.
pub(crate) fn note_delivered_author_face(url: &str, family: &str, weight: f32, style: &str) {
    if font_mode() != FontMode::Lazy {
        return;
    }
    let key = (
        family.to_ascii_lowercase(),
        weight.to_bits(),
        wave_style_tag(style),
    );
    note_author_lazy_face(url, key);
}

/// URLs of author faces that arrived shaping-only and await an outline upgrade.
pub(crate) fn take_pending_author_upgrades() -> Vec<String> {
    FONT_STATE.with(|s| {
        s.author_lazy
            .borrow()
            .iter()
            .map(|(url, _)| url.clone())
            .collect()
    })
}

/// JS-callable: swap one author face set to its full file (custody
/// or re-fetched bytes). Decompresses the woff container, then replaces
/// the face bytes under the same family and descriptors.
#[wasm_bindgen(js_name = "upgradeAuthorFontFace")]
pub fn upgrade_author_font_face(url: String, full_bytes: Vec<u8>) -> bool {
    let Some((_, keys)) = FONT_STATE.with(|s| {
        let mut stash = s.author_lazy.borrow_mut();
        stash
            .iter()
            .position(|(u, _)| *u == url)
            .map(|i| stash.remove(i))
    }) else {
        return false;
    };
    let processed: Vec<u8> = strip_woff_container(full_bytes);
    if processed.is_empty() || !has_outline_tables(&processed) {
        return false;
    }
    note_font_source(&processed, Some(&url), engine_key_for_url(&url));
    let Ok(full) = decode_font_blob(processed) else {
        return false;
    };
    for key in &keys {
        wave_replace_author_face(key, &full);
    }
    true
}

/// JS-callable: register a face a page built with `new FontFace(...)`.
/// Decompresses the container and registers the bytes under the CSS family
/// name, so layout shapes with it on the next pass.
/// https://drafts.csswg.org/css-font-loading/#fontface-interface
pub(crate) fn register_author_face(family: &str, weight: f32, style: &str, bytes: Vec<u8>) -> bool {
    // Page-supplied bytes and their inflated form share one cap, so neither a raw font nor a
    // compressed container that expands past it reaches the registry.
    let cap = MAX_DECOMPRESSED_FONT_BYTES as usize;
    if bytes.len() > cap {
        return false;
    }
    let processed = strip_woff_container(bytes);
    if processed.len() > cap {
        return false;
    }
    if processed.is_empty() || !is_plain_sfnt(&processed) {
        return false;
    }
    if font_mode() != FontMode::Lazy && !has_outline_tables(&processed) {
        return false;
    }
    let style_tag = wave_style_tag(style);
    let dedupe_key = (
        family.to_ascii_lowercase(),
        weight.to_bits(),
        style_tag,
        fx_hash_u64(&processed),
    );
    if FONT_STATE.with(|s| s.author_face_keys.borrow().contains(&dedupe_key)) {
        return true;
    }
    let ok = wave_mirror_author_face(family, weight, style, processed);
    if ok {
        FONT_STATE.with(|s| {
            s.author_face_keys.borrow_mut().insert(dedupe_key);
        });
    }
    ok
}

fn is_plain_sfnt(bytes: &[u8]) -> bool {
    bytes.len() >= SFNT_HEADER_BYTES
        && (bytes[0..4] == [0x00, 0x01, 0x00, 0x00] || &bytes[0..4] == b"OTTO")
}

#[inline(never)]
fn strip_woff_container(bytes: Vec<u8>) -> Vec<u8> {
    match inflate_font_container(&bytes) {
        FontContainer::Inflated(sfnt) => sfnt,
        FontContainer::Sfnt | FontContainer::Refused => bytes,
    }
}

fn strip_fetched_font(bytes: Vec<u8>) -> Vec<u8> {
    let decompressed = strip_woff_container(bytes);
    strip_outline_tables(&decompressed).unwrap_or(decompressed)
}

pub(crate) fn upgrade_recorded_face(path: &str, full_bytes: Vec<u8>) -> bool {
    wave_upgrade_path(path, full_bytes)
}

pub(crate) fn has_pending_lazy_faces() -> bool {
    FONT_STATE.with(|s| !s.wave_lazy_paths.borrow().is_empty())
}

pub(crate) fn pending_lazy_face_paths() -> Vec<String> {
    FONT_STATE.with(|s| s.wave_lazy_paths.borrow().clone())
}

/// JS-callable: asset paths awaiting the full-file swap, in
/// registration order. Empty array outside Lazy mode.
#[wasm_bindgen(js_name = "pendingLazyFontPaths")]
pub fn pending_lazy_font_paths_js() -> Vec<String> {
    if font_mode() != FontMode::Lazy {
        return Vec::new();
    }
    pending_lazy_face_paths()
}

/// JS-callable: swap one recorded face to its full file. Returns
/// true when the swap happened (see upgrade_recorded_face).
#[wasm_bindgen(js_name = "upgradeFontFace")]
pub fn upgrade_font_face(path: String, full_bytes: Vec<u8>) -> bool {
    let _ks_span = tracing::info_span!(
        "wasm.font_upgrade",
        path = %path,
        bytes = full_bytes.len(),
    )
    .entered();
    if font_mode() != FontMode::Lazy {
        return false;
    }
    upgrade_recorded_face(&path, full_bytes)
}

/// JS-callable: flip Lazy→Full once every recorded face has been
/// swapped, so later lazy registrations fetch full files directly.
#[wasm_bindgen(js_name = "finishFontUpgrade")]
pub fn finish_font_upgrade() -> bool {
    if font_mode() == FontMode::Lazy && !has_pending_lazy_faces() {
        set_font_mode(FontMode::Full);
        return true;
    }
    false
}

fn note_font_asset_hash(hash: u64, face_index: u32, path: &'static str) {
    let h = font_data_key(hash, face_index);
    FONT_STATE.with(|s| {
        s.font_asset_hashes.borrow_mut().insert(h, path);
    });
}

fn note_font_asset(bytes: &[u8], path: &'static str) {
    note_font_asset_hash(fx_hash_u64(bytes), 0, path);
}

/// Hash one pending UA face at a time until `hash` matches, so a page pays only for faces it
/// asks about. `blob_content_hash` also seeds the scene's hash cache for the painted face.
fn materialize_ua_face_hash(hash: u64) -> Option<&'static str> {
    loop {
        if let Some(name) = FONT_STATE.with(|s| s.font_asset_hashes.borrow().get(&hash).copied()) {
            return Some(name);
        }
        let next = FONT_STATE.with(|s| s.pending_ua_faces.borrow_mut().pop());
        let (id, face_index, path) = next?;
        let blob_hash = with_wave_font_registry(|reg| {
            reg.font_blob(id).map(|(blob, _)| blob_content_hash(blob))
        });
        if let Some(blob_hash) = blob_hash {
            note_font_asset_hash(blob_hash, face_index, path);
        }
    }
}

pub(crate) fn font_asset_name_for_hash(hash: u64) -> Option<&'static str> {
    FONT_STATE
        .with(|s| s.font_asset_hashes.borrow().get(&hash).copied())
        .or_else(|| materialize_ua_face_hash(hash))
}

/// Register fetched WOFF2 or raw OpenType emoji bytes in the shared registry.
/// Aliases join the Common fallback, so CSS need not name an emoji family.
/// Returns true on the first call and false thereafter.
#[wasm_bindgen]
pub fn register_emoji_font(bytes: &[u8]) -> bool {
    let _ks_span =
        tracing::info_span!("wasm.font_register", kind = "emoji", bytes = bytes.len()).entered();
    if EMOJI_FONT_REGISTERED.with(|c| c.get()) {
        return false;
    }

    let aliases = [
        "Apple Color Emoji",
        "Segoe UI Emoji",
        "Segoe UI Symbol",
        "Noto Color Emoji",
        "EmojiOne",
        "Twemoji Mozilla",
        "Kitesurf Emoji",
    ];

    let mut opentype_bytes = decompress_woff2_or_raw(bytes);

    if crate::renderer_mode() {
        if let Some(stripped) = strip_sfnt_tables(&opentype_bytes, &EMOJI_STRIP_TABLES) {
            opentype_bytes = stripped;
        }
    }

    note_font_asset(&opentype_bytes, "/fonts/noto-color-emoji.woff2");
    if !wave_mirror_emoji(opentype_bytes, &aliases) {
        return false;
    }
    EMOJI_FONT_REGISTERED.with(|c| c.set(true));
    true
}

/// CJK faces by region. SC is the Han default; JP and TC take Han in `lang="ja"` and
/// `lang="zh-TW"` (or HK, MO) text, where the same codepoints have regional glyph forms, and
/// kana prefers JP. Each face carries the CSS family names of its region's platform fonts.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CjkRegion {
    Sc,
    Jp,
    Tc,
}

impl CjkRegion {
    fn path(self) -> &'static str {
        match self {
            Self::Sc => "/fonts/NotoSansCJKsc-Regular.woff2",
            Self::Jp => "/fonts/NotoSansCJKjp-Regular.woff2",
            Self::Tc => "/fonts/NotoSansCJKtc-Regular.woff2",
        }
    }

    fn chain_name(self) -> &'static str {
        match self {
            Self::Sc => "Kitesurf CJK SC",
            Self::Jp => "Kitesurf CJK JP",
            Self::Tc => "Kitesurf CJK TC",
        }
    }

    fn aliases(self) -> &'static [&'static str] {
        match self {
            // Korean has its Hangul script face; its Hanja come from SC.
            Self::Sc => &[
                "PingFang SC",
                "Hiragino Sans GB",
                "Microsoft YaHei",
                "Microsoft YaHei UI",
                "SimHei",
                "SimSun",
                "Source Han Sans SC",
                "Noto Sans CJK SC",
                "Noto Sans SC",
                "Apple SD Gothic Neo",
            ],
            Self::Jp => &[
                "Hiragino Sans",
                "Hiragino Kaku Gothic Pro",
                "Hiragino Kaku Gothic ProN",
                "Yu Gothic",
                "YuGothic",
                "Meiryo",
                "MS Gothic",
                "MS PGothic",
                "Source Han Sans JP",
                "Noto Sans CJK JP",
                "Noto Sans JP",
            ],
            Self::Tc => &[
                "PingFang TC",
                "PingFang HK",
                "Microsoft JhengHei",
                "PMingLiU",
                "Source Han Sans TC",
                "Noto Sans CJK TC",
                "Noto Sans TC",
            ],
        }
    }
}

/// Register a fetched CJK face (WOFF2 or raw OpenType) under its region's aliases. Returns
/// false when the region is already registered or no faces register.
fn register_cjk_region(bytes: &[u8], region: CjkRegion) -> bool {
    let already = FONT_STATE.with(|s| s.wave_cjk_chains.borrow().contains(&region.chain_name()));
    if already {
        return false;
    }
    // As for UA faces: a full-mode page paints canvas and SVG text here, so it keeps outlines.
    let opentype = maybe_strip_for_session(decompress_woff2_or_raw(bytes));
    note_font_asset(&opentype, region.path());
    wave_mirror_cjk_region(opentype, region)
}

fn decompress_woff2_or_raw(bytes: &[u8]) -> Vec<u8> {
    wuff::decompress_woff2(bytes).unwrap_or_else(|_| bytes.to_vec())
}

/// Register Noto Sans CJK SC, the Han default, when content needs CJK. It has no Hangul
/// syllables, which come from the `Hang` script face; Korean text still needs it for Hanja.
/// Returns true only on the first registration.
#[wasm_bindgen]
pub fn register_cjk_font(bytes: &[u8]) -> bool {
    let _ks_span =
        tracing::info_span!("wasm.font_register", kind = "cjk", bytes = bytes.len()).entered();
    if CJK_FONT_REGISTERED.with(|c| c.get()) {
        return false;
    }
    let ok = register_cjk_region(bytes, CjkRegion::Sc);
    if ok {
        CJK_FONT_REGISTERED.with(|c| c.set(true));
    }
    ok
}

/// Register the Japanese (`"JP"`) or Traditional Chinese (`"TC"`) face. Han in text of that
/// language, and kana for JP, prefer it over SC. Unknown regions and repeat calls return false.
#[wasm_bindgen]
pub fn register_cjk_region_font(bytes: &[u8], region: &str) -> bool {
    let _ks_span = tracing::info_span!(
        "wasm.font_register",
        kind = "cjk",
        region,
        bytes = bytes.len()
    )
    .entered();
    let region = match region {
        "JP" => CjkRegion::Jp,
        "TC" => CjkRegion::Tc,
        _ => return false,
    };
    register_cjk_region(bytes, region)
}

const SCRIPT_FONT_ASSETS: &[(&str, &str)] = &[
    // Only for a profile with `latin_fallback`; it joins the rebuilt Common and Latin chains.
    ("Latn", "/fonts/NotoSans.ttf"),
    ("Arab", "/fonts/NotoSansArabic.ttf"),
    ("Hebr", "/fonts/NotoSansHebrew.ttf"),
    ("Deva", "/fonts/NotoSansDevanagari.ttf"),
    ("Thai", "/fonts/NotoSansThai.ttf"),
    ("Beng", "/fonts/NotoSansBengali.ttf"),
    ("Taml", "/fonts/NotoSansTamil.ttf"),
    ("Ethi", "/fonts/NotoSansEthiopic.ttf"),
    ("Guru", "/fonts/NotoSansGurmukhi.ttf"),
    ("Gujr", "/fonts/NotoSansGujarati.ttf"),
    ("Knda", "/fonts/NotoSansKannada.ttf"),
    ("Mlym", "/fonts/NotoSansMalayalam.ttf"),
    ("Telu", "/fonts/NotoSansTelugu.ttf"),
    ("Sinh", "/fonts/NotoSansSinhala.ttf"),
    ("Mymr", "/fonts/NotoSansMyanmar.ttf"),
    ("Khmr", "/fonts/NotoSansKhmer.ttf"),
    ("Laoo", "/fonts/NotoSansLao.ttf"),
    ("Geor", "/fonts/NotoSansGeorgian.ttf"),
    ("Armn", "/fonts/NotoSansArmenian.ttf"),
    // The CJK asset is the Noto Sans SC subset, which has no Hangul syllables.
    ("Hang", "/fonts/NotoSansKR.ttf"),
];

/// Register a fetched Noto face in its script fallback chain. Idempotent per tag.
/// Empty bytes or non-four-byte tags return false. Unknown tags also return false
/// because the renderer needs a matching asset path.
#[wasm_bindgen]
pub fn register_script_font(bytes: Vec<u8>, script_tag: String) -> bool {
    let _ks_span = tracing::info_span!(
        "wasm.font_register",
        kind = "script",
        script = %script_tag,
        bytes = bytes.len(),
    )
    .entered();
    if bytes.is_empty() || script_tag.len() != 4 {
        return false;
    }
    let Some((tag, path)) = SCRIPT_FONT_ASSETS
        .iter()
        .find(|(t, _)| *t == script_tag)
        .copied()
    else {
        return false;
    };
    if FONT_STATE.with(|s| s.script_fonts_registered.borrow().contains(tag)) {
        return false;
    }
    let latin = script_tag == "Latn";
    if latin
        && !UA_FONT_PROFILE
            .with(|c| c.get())
            .is_some_and(|p| p.latin_fallback)
    {
        return false;
    }
    let bytes = maybe_strip_for_session(bytes);
    note_font_asset(&bytes, path);
    wave_mirror_script_font(bytes, &script_tag, path, latin);
    FONT_STATE.with(|s| {
        s.script_fonts_registered.borrow_mut().insert(tag);
    });
    true
}

/// Register a fetched line-break dictionary for a script. Idempotent per script.
/// Empty bytes or unknown tags return false.
#[wasm_bindgen]
pub fn register_line_dictionary(bytes: Vec<u8>, script_tag: String) -> bool {
    let _ks_span = tracing::info_span!(
        "wasm.font_register",
        kind = "line_dictionary",
        script = %script_tag,
        bytes = bytes.len(),
    )
    .entered();
    if bytes.is_empty() || !wave_text::line_dictionary::register_line_dictionary(&script_tag, bytes)
    {
        return false;
    }
    with_wave_font_registry_mut(|reg| reg.bump_generation());
    true
}

fn wave_face_axis_info(bytes: &[u8], face_index: u32) -> (bool, f32, u32) {
    use skrifa::{FontRef, MetadataProvider, Tag};
    let Ok(font) = FontRef::from_index(bytes, face_index) else {
        return (false, 400.0, 0);
    };
    let axes = font.axes();
    let wght = axes.get_by_tag(Tag::new(b"wght"));
    (
        wght.is_some(),
        wght.map_or(400.0, |axis| axis.default_value()),
        axes.len() as u32,
    )
}

fn wave_face_families(
    registry: &wave_text::fonts::FontRegistry,
) -> HashMap<String, Vec<(bool, f32, u32)>> {
    let mut family_by_index: Vec<Option<String>> = vec![None; registry.len()];
    FONT_STATE.with(|s| {
        for ((family_lower, _, _), ids) in s.wave_author_ids.borrow().iter() {
            for id in ids {
                if let Some(slot) = family_by_index.get_mut(id.index() as usize) {
                    *slot = Some(family_lower.clone());
                }
            }
        }
    });
    let special_paths: [(&str, &str); 4] = [
        (CjkRegion::Sc.path(), CjkRegion::Sc.chain_name()),
        (CjkRegion::Jp.path(), CjkRegion::Jp.chain_name()),
        (CjkRegion::Tc.path(), CjkRegion::Tc.chain_name()),
        ("/fonts/noto-color-emoji.woff2", "Kitesurf Emoji"),
    ];
    FONT_STATE.with(|s| {
        for (path, ids) in s.wave_path_ids.borrow().iter() {
            let Some((_, family)) = special_paths.iter().find(|(p, _)| *p == *path) else {
                continue;
            };
            let lower = family.to_ascii_lowercase();
            for (id, _) in ids {
                if let Some(slot) = family_by_index.get_mut(id.index() as usize) {
                    if slot.is_none() {
                        *slot = Some(lower.clone());
                    }
                }
            }
        }
    });
    let mut out: HashMap<String, Vec<(bool, f32, u32)>> = HashMap::new();
    for index in 0..registry.len() {
        let Some(id) = WaveFontId::from_index(index as u32) else {
            continue;
        };
        let Some((blob, face_index)) = registry.font_blob(id) else {
            continue;
        };
        let family = family_by_index
            .get(id.index() as usize)
            .and_then(|slot| slot.clone())
            .or_else(|| {
                wave_font_family_name(blob.data(), face_index).map(|name| name.to_ascii_lowercase())
            });
        let Some(family) = family else {
            continue;
        };
        out.entry(family)
            .or_default()
            .push(wave_face_axis_info(blob.data(), face_index));
    }
    out
}

/// Write an f32 with the same text as `Debug`, without the `{:?}` formatter.
fn write_debug_f32(out: &mut String, value: f32) {
    if !value.is_finite() {
        let _ = write!(out, "{value}");
    } else if value != 0.0 && (value.abs() < 1e-4 || value.abs() >= 1e16) {
        let _ = write!(out, "{value:e}");
    } else {
        let start = out.len();
        let _ = write!(out, "{value}");
        if !out[start..].contains('.') {
            out.push_str(".0");
        }
    }
}

/// Return each registered family and its face attributes as JSON.
#[wasm_bindgen]
pub fn font_families_json() -> String {
    with_wave_font_registry(|registry| {
        let summaries = registry.families_summary();
        let faces_by_family = wave_face_families(registry);
        let mut resolved: Vec<Option<&Vec<(bool, f32, u32)>>> = Vec::with_capacity(summaries.len());
        for summary in &summaries {
            let key = summary.name.to_ascii_lowercase();
            let info = faces_by_family.get(&key).or_else(|| {
                resolved
                    .iter()
                    .zip(summaries.iter())
                    .find_map(|(prev_info, prev_summary)| {
                        let prev_info = (*prev_info)?;
                        (prev_summary.face_count == summary.face_count
                            && prev_summary.weights == summary.weights
                            && prev_summary.styles == summary.styles
                            && prev_summary.has_variable_wght == summary.has_variable_wght)
                            .then_some(prev_info)
                    })
            });
            resolved.push(info);
        }
        let mut out = String::from("[");
        for (family_index, summary) in summaries.iter().enumerate() {
            if family_index != 0 {
                out.push(',');
            }
            out.push_str("{\"family\":");
            let quoted =
                serde_json::to_string(&summary.name).unwrap_or_else(|_| "\"\"".to_string());
            out.push_str(&quoted);
            out.push_str(",\"faceCount\":");
            let _ = write!(&mut out, "{}", summary.face_count);
            out.push_str(",\"faces\":[");
            let info = resolved[family_index];
            for (index, (weight, style)) in summary
                .weights
                .iter()
                .zip(summary.styles.iter())
                .enumerate()
            {
                if index != 0 {
                    out.push(',');
                }
                let style = match style {
                    WaveFontStyle::Normal => "Normal",
                    _ => "Italic",
                };
                let (weight, has_wght, axis_count) =
                    match info.and_then(|faces| faces.get(index).copied()) {
                        Some((true, default_wght, axis_count)) => (default_wght, true, axis_count),
                        Some((has_wght, _, axis_count)) => (*weight, has_wght, axis_count),
                        None => (*weight, summary.has_variable_wght, 0),
                    };
                out.push_str("{\"weight\":");
                write_debug_f32(&mut out, weight);
                out.push_str(",\"style\":\"");
                out.push_str(style);
                out.push_str("\",\"width\":1.0,\"hasWghtAxis\":");
                out.push_str(if has_wght { "true" } else { "false" });
                out.push_str(",\"axisCount\":");
                let _ = write!(&mut out, "{axis_count}");
                out.push('}');
            }
            out.push_str("]}");
        }
        out.push(']');
        out
    })
}

#[cfg(test)]
const NOTO_SANS_TEST_BYTES: &[u8] = include_bytes!("../../../engine/public/fonts/NotoSans.ttf");
#[cfg(test)]
const NOTO_SANS_ITALIC_TEST_BYTES: &[u8] =
    include_bytes!("../../../engine/public/fonts/NotoSans-Italic.ttf");
#[cfg(test)]
const NOTO_SERIF_TEST_BYTES: &[u8] = include_bytes!("../../../engine/public/fonts/NotoSerif.ttf");
#[cfg(test)]
const NOTO_SANS_MONO_TEST_BYTES: &[u8] =
    include_bytes!("../../../engine/public/fonts/NotoSansMono.ttf");
#[cfg(test)]
const NOTO_SANS_SYMBOLS_TEST_BYTES: &[u8] =
    include_bytes!("../../../engine/public/fonts/NotoSansSymbols.ttf");
#[cfg(test)]
const NOTO_SANS_SYMBOLS2_TEST_BYTES: &[u8] =
    include_bytes!("../../../engine/public/fonts/NotoSansSymbols2.ttf");

/// The UA faces a font profile registers, as the asset paths page-script fetches and the renderer
/// paints from, in `register_ua_fonts` argument order, and the platform family names each family
/// answers to. An empty path leaves its slot out. The engine's `cdp/font-profile.ts` validates
/// profile names against this table.
pub(crate) struct UaFontProfile {
    pub name: &'static str,
    /// Upright, italic. Behind sans-serif; also behind system-ui when `system` is empty.
    pub sans: [&'static str; 2],
    /// Upright, italic. Behind system-ui, ui-sans-serif and ui-rounded.
    pub system: [&'static str; 2],
    /// Regular, bold, italic. Behind serif.
    pub serif: [&'static str; 3],
    /// Upright, italic. Named only through `georgia_aliases`.
    pub georgia: [&'static str; 2],
    pub sans_aliases: &'static [&'static str],
    pub system_aliases: &'static [&'static str],
    pub serif_aliases: &'static [&'static str],
    pub georgia_aliases: &'static [&'static str],
    /// page-script fetches the serif faces only for pages that name a serif family.
    pub serif_on_demand: bool,
    /// Noto Sans loads as the `Latn` script face for the Latin codepoints the UA faces lack.
    pub latin_fallback: bool,
}

impl UaFontProfile {
    fn paths(&self) -> [&'static str; 9] {
        let [sans, sans_italic] = self.sans;
        let [system, system_italic] = self.system;
        let [serif, serif_bold, serif_italic] = self.serif;
        let [georgia, georgia_italic] = self.georgia;
        [
            sans,
            sans_italic,
            system,
            system_italic,
            serif,
            serif_bold,
            serif_italic,
            georgia,
            georgia_italic,
        ]
    }

    fn paths_with_mono(&self) -> [&'static str; 10] {
        let [sans, sans_italic, system, system_italic, serif, serif_bold, serif_italic, georgia, georgia_italic] =
            self.paths();
        [
            sans,
            sans_italic,
            system,
            system_italic,
            serif,
            serif_bold,
            serif_italic,
            georgia,
            georgia_italic,
            MONO_PATH,
        ]
    }
}

const MONO_PATH: &str = "/fonts/NotoSansMono.ttf";

/// `noto`, the default: Noto Sans behind every sans generic, Noto Serif behind every serif
/// generic, and no platform family names. Serif registers eagerly because the CSS initial
/// `font-family` is `serif`: deferring it would flip default-styled text between sans and serif
/// depending on whether another page in the isolate happened to name a serif family.
const NOTO_PROFILE: UaFontProfile = UaFontProfile {
    name: "noto",
    sans: ["/fonts/NotoSans.ttf", "/fonts/NotoSans-Italic.ttf"],
    system: ["", ""],
    serif: ["/fonts/NotoSerif.ttf", "", ""],
    georgia: ["", ""],
    sans_aliases: &[],
    system_aliases: &[],
    serif_aliases: &[],
    georgia_aliases: &[],
    serif_on_demand: false,
    latin_fallback: false,
};

/// `macos`: families resolve as in Chrome on macOS. Arimo, Tinos and Gelasio match Arial, Times
/// New Roman and Georgia advance for advance at 400 and 700, but Tinos bold italic is synthesized
/// from the italic, and variable Arimo and Gelasio render 500 and 600 where Chrome snaps to 400 or
/// 700. Inter stands in for SF Pro; Segoe UI stays unaliased, so a stack naming it moves on.
const MACOS_PROFILE: UaFontProfile = UaFontProfile {
    name: "macos",
    sans: ["/fonts/Arimo.ttf", "/fonts/Arimo-Italic.ttf"],
    system: [
        "/fonts/InterVariable.ttf",
        "/fonts/InterVariable-Italic.ttf",
    ],
    serif: [
        "/fonts/Tinos-Regular.ttf",
        "/fonts/Tinos-Bold.ttf",
        "/fonts/Tinos-Italic.ttf",
    ],
    georgia: ["/fonts/Gelasio.ttf", "/fonts/Gelasio-Italic.ttf"],
    sans_aliases: &["Arial", "Helvetica", "Helvetica Neue", "Liberation Sans"],
    // Blitz maps -apple-system to system-ui only on Apple targets, never in wasm.
    system_aliases: &[
        "-apple-system",
        "BlinkMacSystemFont",
        "SF Pro",
        "SF Pro Text",
        "SF Pro Display",
    ],
    serif_aliases: &["Times", "Times New Roman", "Liberation Serif"],
    georgia_aliases: &["Georgia"],
    serif_on_demand: false,
    latin_fallback: true,
};

const UA_FONT_PROFILES: [&UaFontProfile; 2] = [&NOTO_PROFILE, &MACOS_PROFILE];

struct StaticFontHash {
    path: &'static str,
    len: usize,
    head: u64,
    tail: u64,
    hash: u64,
}

/// Const fx_hash_u64 of each shipped UA face (full and shaping), keyed by path and a length and
/// edge fingerprint. A test checks every entry against the bundled asset.
const STATIC_UA_FONT_HASHES: &[StaticFontHash] = &[
    StaticFontHash {
        path: "/fonts/NotoSans.ttf",
        len: 1307768,
        head: 0x0001150000000100,
        tail: 0x00000083ece2e90b,
        hash: 0xaac1f90e79d54fa6,
    },
    StaticFontHash {
        path: "/fonts/NotoSans.ttf",
        len: 397816,
        head: 0x8000120000000100,
        tail: 0x008d04b085ff01b8,
        hash: 0x1c7a306a56e6ed13,
    },
    StaticFontHash {
        path: "/fonts/NotoSans-Italic.ttf",
        len: 1418720,
        head: 0x0001150000000100,
        tail: 0x0083ece2e90b0505,
        hash: 0xacc2419f7ad60450,
    },
    StaticFontHash {
        path: "/fonts/NotoSans-Italic.ttf",
        len: 415060,
        head: 0x8000120000000100,
        tail: 0x008d04b085ff01b8,
        hash: 0xabda44f3b7394981,
    },
    StaticFontHash {
        path: "/fonts/NotoSerif.ttf",
        len: 1149656,
        head: 0x0001140000000100,
        tail: 0x8413131316161105,
        hash: 0x4ac5c0dd2da6ef65,
    },
    StaticFontHash {
        path: "/fonts/NotoSerif.ttf",
        len: 233168,
        head: 0x8000110000000100,
        tail: 0x008d04b085ff01b8,
        hash: 0xba9d50e9e22e1b5a,
    },
    StaticFontHash {
        path: "/fonts/Arimo.ttf",
        len: 496268,
        head: 0x0001130000000100,
        tail: 0x00000083171a1e1e,
        hash: 0x0d4f39dc6ea6df70,
    },
    StaticFontHash {
        path: "/fonts/Arimo.ttf",
        len: 113308,
        head: 0x8000100000000100,
        tail: 0x008d04b085ff01b8,
        hash: 0xec14d4e345e74ee0,
    },
    StaticFontHash {
        path: "/fonts/Arimo-Italic.ttf",
        len: 543196,
        head: 0x0001130000000100,
        tail: 0x0083211e1e1e1715,
        hash: 0xe0c862787b891447,
    },
    StaticFontHash {
        path: "/fonts/Arimo-Italic.ttf",
        len: 118720,
        head: 0x8000100000000100,
        tail: 0x008d04b085ff01b8,
        hash: 0xbbb147a12083b0dd,
    },
    StaticFontHash {
        path: "/fonts/InterVariable.ttf",
        len: 879708,
        head: 0x0001130000000100,
        tail: 0x8481f80081848108,
        hash: 0x3fb62c05382d9012,
    },
    StaticFontHash {
        path: "/fonts/InterVariable.ttf",
        len: 272908,
        head: 0x8000100000000100,
        tail: 0x0000006e632e7466,
        hash: 0x2818669b28f58ebe,
    },
    StaticFontHash {
        path: "/fonts/InterVariable-Italic.ttf",
        len: 910252,
        head: 0x0001130000000100,
        tail: 0x84812100818481c9,
        hash: 0x23eeceac0aaa5c40,
    },
    StaticFontHash {
        path: "/fonts/InterVariable-Italic.ttf",
        len: 276528,
        head: 0x8000100000000100,
        tail: 0x0000006e632e626d,
        hash: 0x088f5e639385212e,
    },
    StaticFontHash {
        path: "/fonts/Tinos-Regular.ttf",
        len: 521588,
        head: 0x0001120000000100,
        tail: 0x8d048e0403001f05,
        hash: 0xcd44c9d935c6c9ed,
    },
    StaticFontHash {
        path: "/fonts/Tinos-Regular.ttf",
        len: 70140,
        head: 0x8000100000000100,
        tail: 0x0000004444000664,
        hash: 0xe61fbca79d62c79c,
    },
    StaticFontHash {
        path: "/fonts/Tinos-Bold.ttf",
        len: 597880,
        head: 0x0001120000000100,
        tail: 0x8d048e0403001f05,
        hash: 0x133679c3d39fedf3,
    },
    StaticFontHash {
        path: "/fonts/Tinos-Bold.ttf",
        len: 110228,
        head: 0x8000100000000100,
        tail: 0x0000004444000664,
        hash: 0xea847ebaeb7b5fbd,
    },
    StaticFontHash {
        path: "/fonts/Tinos-Italic.ttf",
        len: 565016,
        head: 0x0001120000000100,
        tail: 0x8d048e0403001f05,
        hash: 0xd1c8fe6585bd216e,
    },
    StaticFontHash {
        path: "/fonts/Tinos-Italic.ttf",
        len: 108788,
        head: 0x8000100000000100,
        tail: 0x0000004444000664,
        hash: 0x6adfc345633b3cd5,
    },
    StaticFontHash {
        path: "/fonts/Gelasio.ttf",
        len: 168556,
        head: 0x0001150000000100,
        tail: 0x000000832314dde4,
        hash: 0x931fa0732a72e618,
    },
    StaticFontHash {
        path: "/fonts/Gelasio.ttf",
        len: 40412,
        head: 0x8000120000000100,
        tail: 0x008d04b085ff01b8,
        hash: 0xd713f6e1a38d70cf,
    },
    StaticFontHash {
        path: "/fonts/Gelasio-Italic.ttf",
        len: 174212,
        head: 0x0001150000000100,
        tail: 0x0085afaf01852828,
        hash: 0x361d93a8fc55bc6d,
    },
    StaticFontHash {
        path: "/fonts/Gelasio-Italic.ttf",
        len: 39568,
        head: 0x8000120000000100,
        tail: 0x008d04b085ff01b8,
        hash: 0xb1f6b9a365146e1e,
    },
    StaticFontHash {
        path: "/fonts/NotoSansMono.ttf",
        len: 929904,
        head: 0x0001150000000100,
        tail: 0x844041eaea1e1e11,
        hash: 0xdfd2f972004bbffd,
    },
    StaticFontHash {
        path: "/fonts/NotoSansMono.ttf",
        len: 104708,
        head: 0x8000120000000100,
        tail: 0x008d04b085ff01b8,
        hash: 0x1011647ff41844db,
    },
];

fn ua_font_profile(name: &str) -> Option<&'static UaFontProfile> {
    UA_FONT_PROFILES.into_iter().find(|p| p.name == name)
}

/// JS-callable: the profile's UA faces as JSON, `{faces, serifOnDemand, latinFallback}` with
/// `faces` in `register_ua_fonts` order ("" = none), so page-script fetches exactly what
/// registration records. Empty for an unknown profile.
#[wasm_bindgen(js_name = "uaFontProfile")]
pub fn ua_font_profile_json(profile: &str) -> String {
    #[derive(serde::Serialize)]
    struct UaProfileJson {
        faces: [&'static str; 9],
        #[serde(rename = "serifOnDemand")]
        serif_on_demand: bool,
        #[serde(rename = "latinFallback")]
        latin_fallback: bool,
    }
    let Some(p) = ua_font_profile(profile) else {
        return String::new();
    };
    serde_json::to_string(&UaProfileJson {
        faces: p.paths(),
        serif_on_demand: p.serif_on_demand,
        latin_fallback: p.latin_fallback,
    })
    .unwrap_or_default()
}

/// UA face bytes in `UaFontProfile` slot order. Sans is required; an empty face is skipped and
/// its generics fall back to sans.
#[derive(Default)]
pub(crate) struct UaFontBytes {
    pub sans: [Vec<u8>; 2],
    pub system: [Vec<u8>; 2],
    pub serif: [Vec<u8>; 3],
    pub georgia: [Vec<u8>; 2],
    pub mono: Vec<u8>,
}

impl UaFontBytes {
    fn slots_mut(&mut self) -> [&mut Vec<u8>; 10] {
        let [sans, sans_italic] = &mut self.sans;
        let [system, system_italic] = &mut self.system;
        let [serif, serif_bold, serif_italic] = &mut self.serif;
        let [georgia, georgia_italic] = &mut self.georgia;
        [
            sans,
            sans_italic,
            system,
            system_italic,
            serif,
            serif_bold,
            serif_italic,
            georgia,
            georgia_italic,
            &mut self.mono,
        ]
    }
}

/// Register one symbol-tier face in the Common chain, after the faces already in it.
/// The symbol-tier faces in chain order. The faces overlap (Math also maps ✓ and ▾), and the
/// first face that covers a cluster draws it, so the order must not follow fetch timing.
#[derive(Clone, Copy)]
enum SymbolFace {
    Symbols = 0,
    Symbols2 = 1,
    Math = 2,
}

impl SymbolFace {
    fn path(self) -> &'static str {
        match self {
            Self::Symbols => "/fonts/NotoSansSymbols.ttf",
            Self::Symbols2 => "/fonts/NotoSansSymbols2.ttf",
            Self::Math => "/fonts/NotoSansMath.ttf",
        }
    }
}

fn register_symbol_face(bytes: Vec<u8>, face: SymbolFace) {
    let bytes = maybe_strip_for_session(bytes);
    note_font_asset(&bytes, face.path());
    wave_mirror_symbol_face(bytes, face);
}

/// Lazily register the symbol fallback faces. Symbols bytes register the first face; Symbols 2
/// bytes may come in the same call, or alone once script text demands it. A call with nothing
/// left to register returns false.
#[wasm_bindgen]
pub fn register_symbol_fonts(symbols_bytes: Vec<u8>, symbols2_bytes: Vec<u8>) -> bool {
    let _ks_span = tracing::info_span!(
        "wasm.font_register",
        kind = "symbols",
        bytes = symbols_bytes.len() + symbols2_bytes.len()
    )
    .entered();
    let first = !SYMBOL_FONTS_REGISTERED.with(|c| c.get()) && !symbols_bytes.is_empty();
    let second = !SYMBOLS2_FONTS_REGISTERED.with(|c| c.get()) && !symbols2_bytes.is_empty();
    if !first && !second {
        return false;
    }
    if first {
        register_symbol_face(symbols_bytes, SymbolFace::Symbols);
    }
    if second {
        register_symbol_face(symbols2_bytes, SymbolFace::Symbols2);
    }
    SYMBOL_FONTS_REGISTERED.with(|c| c.set(first || c.get()));
    SYMBOLS2_FONTS_REGISTERED.with(|c| c.set(second || c.get()));
    true
}

/// Lazily register Noto Sans Math, the symbol-tier face for codepoints only it covers, after
/// the other symbol faces. Later calls return false.
#[wasm_bindgen]
pub fn register_math_font(bytes: Vec<u8>) -> bool {
    let _ks_span =
        tracing::info_span!("wasm.font_register", kind = "math", bytes = bytes.len()).entered();
    if SYMBOL_MATH_REGISTERED.with(|c| c.get()) || bytes.is_empty() {
        return false;
    }
    register_symbol_face(bytes, SymbolFace::Math);
    SYMBOL_MATH_REGISTERED.with(|c| c.set(true));
    true
}

/// Return the registered mono advance per em, or zero when unavailable.
#[wasm_bindgen(js_name = "monoAdvancePerEm")]
pub fn mono_advance_per_em() -> f32 {
    with_wave_font_registry(|registry| registry.mono_advance_per_em())
}

/// Register the profile's UA fonts before constructing a DomHandle. Each argument is the face at
/// the matching `uaFontProfile` path ("" paths take empty bytes). Sans and its italic are
/// required; an empty optional face leaves its generics on sans. An unknown profile, missing
/// required bytes or a repeat call returns false.
#[wasm_bindgen]
#[allow(clippy::too_many_arguments)]
pub fn register_ua_fonts(
    sans_bytes: Vec<u8>,
    sans_italic_bytes: Vec<u8>,
    system_bytes: Vec<u8>,
    system_italic_bytes: Vec<u8>,
    serif_bytes: Vec<u8>,
    serif_bold_bytes: Vec<u8>,
    serif_italic_bytes: Vec<u8>,
    georgia_bytes: Vec<u8>,
    georgia_italic_bytes: Vec<u8>,
    mono_bytes: Vec<u8>,
    profile: &str,
) -> bool {
    wave_register_ua_font_set(
        UaFontBytes {
            sans: [sans_bytes, sans_italic_bytes],
            system: [system_bytes, system_italic_bytes],
            serif: [serif_bytes, serif_bold_bytes, serif_italic_bytes],
            georgia: [georgia_bytes, georgia_italic_bytes],
            mono: mono_bytes,
        },
        profile,
    )
}

#[inline(never)]
fn wave_register_ua_font_set(mut faces: UaFontBytes, profile: &str) -> bool {
    let _ks_span = tracing::info_span!("wasm.font_register", kind = "ua", profile).entered();
    if UA_FONTS_REGISTERED.with(|c| c.get()) {
        return false;
    }
    let Some(profile) = ua_font_profile(profile) else {
        return false;
    };
    if faces.sans[0].is_empty() || faces.sans[1].is_empty() {
        return false;
    }
    for slot in faces.slots_mut() {
        if !slot.is_empty() {
            *slot = maybe_strip_for_session(std::mem::take(slot));
        }
    }
    wave_populate_ua_fonts(faces, profile);
    seed_static_ua_blob_hashes(profile);
    defer_ua_face_hashes(profile);
    UA_FONT_PROFILE.with(|c| c.set(Some(profile)));
    UA_FONTS_REGISTERED.with(|c| c.set(true));
    true
}

fn static_ua_font_hash(path: &str, bytes: &[u8]) -> Option<u64> {
    let len = bytes.len();
    if len < 8 {
        return None;
    }
    let head = u64::from_le_bytes(bytes[..8].try_into().ok()?);
    let tail = u64::from_le_bytes(bytes[len - 8..].try_into().ok()?);
    STATIC_UA_FONT_HASHES
        .iter()
        .find(|e| e.path == path && e.len == len && e.head == head && e.tail == tail)
        .map(|e| e.hash)
}

/// Seed the scene hash cache for registered UA faces matching a shipped asset, so the first
/// paint reuses the compile-time hash instead of scanning the font bytes.
fn seed_static_ua_blob_hashes(profile: &UaFontProfile) {
    let entries: Vec<(&'static str, Vec<(WaveFontId, u32)>)> = FONT_STATE.with(|s| {
        let map = s.wave_path_ids.borrow();
        profile
            .paths_with_mono()
            .into_iter()
            .filter_map(|path| map.get(path).map(|ids| (path, ids.clone())))
            .collect()
    });
    with_wave_font_registry(|reg| {
        for (path, ids) in &entries {
            for &(id, _) in ids {
                let Some((blob, _)) = reg.font_blob(id) else {
                    continue;
                };
                if let Some(hash) = static_ua_font_hash(path, blob.data()) {
                    remember_blob_hash(blob, hash);
                }
            }
        }
    });
}

/// Queue registered UA faces last-first so `pop` yields the first profile face on a lookup.
fn defer_ua_face_hashes(profile: &UaFontProfile) {
    FONT_STATE.with(|s| {
        let paths = s.wave_path_ids.borrow();
        let mut pending = s.pending_ua_faces.borrow_mut();
        for path in profile.paths_with_mono().into_iter().rev() {
            let Some(entries) = paths.get(path) else {
                continue;
            };
            for &(id, face_index) in entries {
                pending.push((id, face_index, path));
            }
        }
    });
}

#[cfg(test)]
pub fn make_font_context() -> WaveFontRegistry {
    build_initial_wave_fonts()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paint::font_container::declared_sfnt_size;

    // A cluster may need a family face other than the best/default match.
    // Verify that the registry keeps every registered subset face.
    #[test]
    fn query_offers_all_same_attribute_family_faces() {
        let mut registry = WaveFontRegistry::new();
        for _ in 0..3 {
            let ids = registry
                .register_font_bytes(NOTO_SANS_TEST_BYTES.to_vec(), Some("RangeFont"), Vec::new())
                .expect("face registered");
            assert!(!ids.is_empty(), "face registered");
        }
        let summary = registry
            .families_summary()
            .into_iter()
            .find(|family| family.name == "RangeFont")
            .expect("family summary");
        assert_eq!(summary.face_count, 3, "all three family faces kept");
        assert!(registry
            .resolve(
                &["RangeFont"],
                WaveGenericFamily::SansSerif,
                400.0,
                WaveFontStyle::Normal,
                Some('H')
            )
            .is_some());
    }

    #[test]
    fn ua_face_hashes_wait_for_first_lookup() {
        reset_shared_wave_fonts();
        FONT_STATE.with(|s| s.font_asset_hashes.borrow_mut().clear());
        let sans = NOTO_SANS_TEST_BYTES.to_vec();
        let sans_key = font_data_key(fx_hash_u64(&sans), 0);
        assert!(register_ua_fonts(
            sans,
            NOTO_SANS_ITALIC_TEST_BYTES.to_vec(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            "noto",
        ));
        assert!(!FONT_STATE.with(|s| s.font_asset_hashes.borrow().contains_key(&sans_key)));
        assert_eq!(
            font_asset_name_for_hash(sans_key),
            Some("/fonts/NotoSans.ttf")
        );
        reset_shared_wave_fonts();
        FONT_STATE.with(|s| s.font_asset_hashes.borrow_mut().clear());
    }

    #[test]
    fn static_ua_font_hashes_match_shipped_assets() {
        let paths = NOTO_PROFILE
            .paths_with_mono()
            .into_iter()
            .chain(MACOS_PROFILE.paths_with_mono())
            .filter(|p| !p.is_empty());
        for path in paths {
            for file in [path.to_string(), path.replace(".ttf", ".shaping.otf")] {
                let bytes = read_asset(file.trim_start_matches("/fonts/"));
                assert_eq!(
                    static_ua_font_hash(path, &bytes),
                    Some(fx_hash_u64(&bytes)),
                    "{file}"
                );
            }
        }
        let mut tampered = read_asset("NotoSans.ttf");
        tampered[0] ^= 1;
        assert_eq!(static_ua_font_hash("/fonts/NotoSans.ttf", &tampered), None);
    }

    #[test]
    fn register_emoji_font_short_circuits_repeated_calls() {
        reset_shared_wave_fonts();
        let first = register_emoji_font(NOTO_SANS_TEST_BYTES);
        let second = register_emoji_font(NOTO_SANS_TEST_BYTES);
        assert!(first, "first registration should return true");
        assert!(!second, "second registration should be a no-op");
        reset_shared_wave_fonts();
    }

    fn sfnt_tags(bytes: &[u8]) -> Vec<[u8; 4]> {
        let n = u16::from_be_bytes([bytes[4], bytes[5]]) as usize;
        (0..n)
            .map(|i| bytes[12 + i * 16..12 + i * 16 + 4].try_into().unwrap())
            .collect()
    }

    fn num_glyphs(bytes: &[u8]) -> u16 {
        let n = u16::from_be_bytes([bytes[4], bytes[5]]) as usize;
        for i in 0..n {
            let e = 12 + i * 16;
            if &bytes[e..e + 4] == b"maxp" {
                let off = u32::from_be_bytes(bytes[e + 8..e + 12].try_into().unwrap()) as usize;
                return u16::from_be_bytes([bytes[off + 4], bytes[off + 5]]);
            }
        }
        0
    }

    #[test]
    fn strip_sfnt_tables_drops_render_tables_keeps_shaping() {
        let src = NOTO_SANS_SYMBOLS2_TEST_BYTES;
        let tags_before = sfnt_tags(src);
        assert!(tags_before.contains(b"post"));
        let stripped = strip_sfnt_tables(src, &[*b"post"]).expect("strips");
        let tags_after = sfnt_tags(&stripped);
        assert!(!tags_after.contains(b"post"));
        assert!(tags_after.contains(b"cmap"));
        assert!(tags_after.contains(b"hmtx"));
        assert_eq!(tags_after.len(), tags_before.len() - 1);
        assert_eq!(num_glyphs(src), num_glyphs(&stripped));
        assert!(stripped.len() < src.len());

        let mut registry = WaveFontRegistry::new();
        let ids = registry
            .register_font_bytes(stripped, None, Vec::new())
            .expect("registry accepts stripped sfnt");
        assert!(!ids.is_empty());
    }

    fn synthetic_sfnt(tables: &[([u8; 4], u32, u32)], body: usize) -> Vec<u8> {
        let mut out = vec![0x00, 0x01, 0x00, 0x00];
        out.extend_from_slice(&(tables.len() as u16).to_be_bytes());
        out.extend_from_slice(&[0; 6]);
        for (tag, off, len) in tables {
            out.extend_from_slice(tag);
            out.extend_from_slice(&[0; 4]);
            out.extend_from_slice(&off.to_be_bytes());
            out.extend_from_slice(&len.to_be_bytes());
        }
        out.resize(out.len() + body, 0);
        out
    }

    #[test]
    fn strip_sfnt_tables_refuses_a_wrapping_table_range() {
        let font = synthetic_sfnt(
            &[(*b"cmap", 44, 4), (*b"post", 0x8000_0000, 0x8000_0010)],
            8,
        );
        assert!(strip_sfnt_tables(&font, &[*b"post"]).is_none());
    }

    #[test]
    fn strip_sfnt_tables_bounds_rebuild_of_overlapping_tables() {
        let mut font = synthetic_sfnt(
            &[(*b"cmap", 60, 8), (*b"post", 68, 4), (*b"name", 72, 0)],
            12,
        );
        font[60..68].copy_from_slice(b"payload!");
        let out = strip_sfnt_tables(&font, &[*b"post"]).expect("disjoint tables fit the bound");
        assert_eq!(sfnt_tags(&out), vec![*b"cmap", *b"name"]);
        assert_eq!(&out[44..], b"payload!");
        assert_eq!(&out[36..44], &[0, 0, 0, 52, 0, 0, 0, 0]);

        let font = synthetic_sfnt(
            &[
                (*b"cmap", 92, 60),
                (*b"post", 92, 60),
                (*b"name", 92, 60),
                (*b"head", 92, 60),
                (*b"hhea", 92, 60),
            ],
            60,
        );
        assert!(strip_sfnt_tables(&font, &[*b"post"]).is_none());
    }

    #[test]
    fn strip_sfnt_tables_writes_search_fields_for_one_table() {
        let font = synthetic_sfnt(&[(*b"cmap", 44, 4), (*b"post", 48, 4)], 8);
        let out = strip_sfnt_tables(&font, &[*b"post"]).expect("strips");
        assert_eq!(&out[4..12], &[0, 1, 0, 16, 0, 0, 0, 0]);
    }

    #[test]
    fn strip_sfnt_tables_none_when_nothing_to_drop() {
        assert!(strip_sfnt_tables(NOTO_SANS_SYMBOLS2_TEST_BYTES, &[*b"CBDT", *b"COLR"]).is_none());
        assert!(strip_sfnt_tables(b"ttcf1234", &EMOJI_STRIP_TABLES).is_none());
        assert!(strip_sfnt_tables(&[0u8; 4], &EMOJI_STRIP_TABLES).is_none());
    }

    #[test]
    fn strip_real_emoji_font_drops_bitmap_bulk() {
        let woff2: &[u8] = include_bytes!("../../../engine/public/fonts/noto-color-emoji.woff2");
        let full = wuff::decompress_woff2(woff2).expect("asset is woff2");
        let tags = sfnt_tags(&full);
        assert!(
            tags.contains(b"CBDT") || tags.contains(b"COLR"),
            "emoji asset carries color/bitmap tables"
        );
        let stripped = strip_sfnt_tables(&full, &EMOJI_STRIP_TABLES).expect("strips");
        let tags_after = sfnt_tags(&stripped);
        assert!(!tags_after.contains(b"CBDT"));
        assert!(!tags_after.contains(b"CBLC"));
        assert!(!tags_after.contains(b"COLR"));
        assert!(tags_after.contains(b"cmap"));
        assert_eq!(num_glyphs(&full), num_glyphs(&stripped));
        assert!(!tags_after.contains(b"glyf"));
        assert!(
            stripped.len() * 10 < full.len(),
            "expected >=10x shrink, got {} -> {}",
            full.len(),
            stripped.len()
        );
        let mut registry = WaveFontRegistry::new();
        assert!(!registry
            .register_font_bytes(stripped, None, Vec::new())
            .expect("registry accepts stripped emoji")
            .is_empty());
    }

    #[test]
    fn strip_real_cjk_font_drops_outline_bulk() {
        let woff2: &[u8] =
            include_bytes!("../../../engine/public/fonts/NotoSansCJKsc-Regular.woff2");
        let full = wuff::decompress_woff2(woff2).expect("asset is woff2");
        let tags = sfnt_tags(&full);
        assert!(
            tags.contains(b"CFF ") || tags.contains(b"glyf"),
            "cjk asset carries outline tables"
        );
        let stripped = strip_sfnt_tables(&full, &OUTLINE_STRIP_TABLES).expect("strips");
        let tags_after = sfnt_tags(&stripped);
        assert!(!tags_after.contains(b"CFF "));
        assert!(!tags_after.contains(b"glyf"));
        assert!(tags_after.contains(b"cmap"));
        assert!(tags_after.contains(b"hmtx"));
        assert_eq!(num_glyphs(&full), num_glyphs(&stripped));
        assert!(
            stripped.len() * 4 < full.len(),
            "expected >=4x shrink, got {} -> {}",
            full.len(),
            stripped.len()
        );
        let mut registry = WaveFontRegistry::new();
        assert!(!registry
            .register_font_bytes(stripped, None, Vec::new())
            .expect("registry accepts stripped cjk")
            .is_empty());
    }

    // Generate the shaping assets with `cargo test -- --ignored generate_shaping_assets`.
    // They avoid a 24 MiB CJK WOFF2 transient in Wasm, whose linear memory never shrinks.
    // Raw SFNT files are smaller than WOFF2 and pass through register_* unchanged.
    #[test]
    #[ignore]
    fn generate_shaping_assets() {
        let out_dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../engine/public/fonts");
        let mut cjk_sizes = Vec::new();
        for region in ["sc", "jp", "tc"] {
            let name = format!("NotoSansCJK{region}-Regular");
            let woff2 = std::fs::read(format!("{out_dir}/{name}.woff2"))
                .unwrap_or_else(|e| panic!("read {name}.woff2: {e}"));
            let cjk = wuff::decompress_woff2(&woff2).expect("woff2");
            let stripped = strip_sfnt_tables(&cjk, &OUTLINE_STRIP_TABLES).expect("strips");
            std::fs::write(format!("{out_dir}/{name}.shaping.otf"), &stripped).unwrap();
            cjk_sizes.push((name, cjk.len(), stripped.len()));
        }
        let emoji_woff2: &[u8] =
            include_bytes!("../../../engine/public/fonts/noto-color-emoji.woff2");
        let emoji = wuff::decompress_woff2(emoji_woff2).expect("woff2");
        let emoji_stripped = strip_sfnt_tables(&emoji, &EMOJI_STRIP_TABLES).expect("strips");
        std::fs::write(
            format!("{out_dir}/noto-color-emoji.shaping.otf"),
            &emoji_stripped,
        )
        .unwrap();
        println!(
            "cjk {cjk_sizes:?}, emoji {} -> {} bytes",
            emoji.len(),
            emoji_stripped.len()
        );

        for name in UA_TTF_FACES {
            let full = std::fs::read(format!("{out_dir}/{name}.ttf"))
                .unwrap_or_else(|e| panic!("read {name}.ttf: {e}"));
            assert!(
                !sfnt_has_table(&full, b"gvar") || sfnt_has_table(&full, b"HVAR"),
                "{name}: gvar without HVAR — strip would move advances"
            );
            let stripped =
                strip_outline_tables(&full).unwrap_or_else(|| panic!("{name}: nothing stripped"));
            assert!(!has_outline_tables(&stripped));
            assert!(!sfnt_has_table(&stripped, b"gvar"));
            assert_eq!(num_glyphs(&full), num_glyphs(&stripped));
            std::fs::write(format!("{out_dir}/{name}.shaping.otf"), &stripped).unwrap();
            println!("{name} {} -> {} bytes", full.len(), stripped.len());
        }
    }

    const UA_TTF_FACES: &[&str] = &[
        "NotoSans",
        "NotoSans-Italic",
        "NotoSerif",
        "Arimo",
        "Arimo-Italic",
        "InterVariable",
        "InterVariable-Italic",
        "Tinos-Regular",
        "Tinos-Bold",
        "Tinos-Italic",
        "Gelasio",
        "Gelasio-Italic",
        "NotoSansMono",
        "NotoSansSymbols",
        "NotoSansSymbols2",
        "NotoSansMath",
        "NotoSansArabic",
        "NotoSansHebrew",
        "NotoSansDevanagari",
        "NotoSansThai",
        "NotoSansBengali",
        "NotoSansTamil",
        "NotoSansEthiopic",
        "NotoSansGurmukhi",
        "NotoSansGujarati",
        "NotoSansKannada",
        "NotoSansMalayalam",
        "NotoSansTelugu",
        "NotoSansSinhala",
        "NotoSansMyanmar",
        "NotoSansKhmer",
        "NotoSansLao",
        "NotoSansGeorgian",
        "NotoSansArmenian",
        "NotoSansKR",
    ];

    #[test]
    fn strip_outline_tables_handles_variable_fonts() {
        let full = read_asset("NotoSans.ttf");
        assert!(sfnt_has_table(&full, b"gvar"));
        assert!(sfnt_has_table(&full, b"HVAR"));
        let stripped = strip_outline_tables(&full).expect("strips");
        assert!(!sfnt_has_table(&stripped, b"glyf"));
        assert!(!sfnt_has_table(&stripped, b"gvar"));
        assert!(!has_outline_tables(&stripped));
        assert!(sfnt_has_table(&stripped, b"HVAR"));
        assert!(sfnt_has_table(&stripped, b"cmap"));
        assert!(sfnt_has_table(&stripped, b"hmtx"));
        assert!(sfnt_has_table(&stripped, b"GPOS"));
        assert!(sfnt_has_table(&stripped, b"GSUB"));
        assert_eq!(num_glyphs(&full), num_glyphs(&stripped));
        assert!(
            stripped.len() * 2 < full.len(),
            "expected >=2x shrink, got {} -> {}",
            full.len(),
            stripped.len()
        );
        let mut registry = WaveFontRegistry::new();
        assert!(!registry
            .register_font_bytes(stripped, None, Vec::new())
            .expect("registry accepts stripped variable font")
            .is_empty());
    }

    #[test]
    fn strip_font_for_shaping_accepts_every_font_container() {
        let full = read_asset("NotoSans.ttf");
        let out = strip_font_for_shaping(full.clone()).expect("ttf strips");
        assert!(!has_outline_tables(&out));
        assert!(sfnt_has_table(&out, b"cmap"));
        assert_eq!(num_glyphs(&full), num_glyphs(&out));

        let woff2 = read_asset("noto-color-emoji.woff2");
        let out = strip_font_for_shaping(woff2).expect("woff2 strips");
        assert!(!has_outline_tables(&out));
        assert!(sfnt_has_table(&out, b"head"));
    }

    #[test]
    fn strip_font_for_shaping_accepts_bytes_after_the_brotli_stream() {
        // Some woff2 files (FontAwesome 6) count alignment padding in totalCompressedSize, so
        // bytes follow brotli's end of stream. wuff before 0.2.9 panicked on them. Rebuild that
        // shape from a shipped font: 4 trailing bytes counted in the block keep it 4-aligned.
        let mut woff2 = read_asset("inter-latin-variable.woff2");
        let be32 = |b: &[u8], at: usize| u32::from_be_bytes(b[at..at + 4].try_into().unwrap());
        assert_eq!(
            be32(&woff2, 8) as usize,
            woff2.len(),
            "no metadata or private block may follow the compressed data"
        );
        let length = be32(&woff2, 8) + 4;
        let compressed = be32(&woff2, 20) + 4;
        woff2.extend_from_slice(&[0; 4]);
        woff2[8..12].copy_from_slice(&length.to_be_bytes());
        woff2[20..24].copy_from_slice(&compressed.to_be_bytes());

        let out = strip_font_for_shaping(woff2).expect("padded woff2 strips");
        assert!(sfnt_has_table(&out, b"cmap"));
        assert!(!has_outline_tables(&out));
    }

    #[test]
    fn strip_font_for_shaping_refuses_a_declared_inflation_bomb() {
        let real = read_asset("noto-color-emoji.woff2");
        assert!(strip_font_for_shaping(real.clone()).is_some());
        let declared = declared_sfnt_size(&real).expect("woff2 header");
        assert!(
            declared <= MAX_DECOMPRESSED_FONT_BYTES,
            "real face must pass"
        );

        let mut bomb = real.clone();
        bomb[16..20].copy_from_slice(&(1024u32 * 1024 * 1024).to_be_bytes());
        assert!(
            strip_font_for_shaping(bomb).is_none(),
            "bomb must be refused"
        );

        assert!(strip_font_for_shaping(b"wOF2\x00\x01\x00\x00".to_vec()).is_none());
    }

    #[test]
    fn strip_font_for_shaping_fails_closed_on_anything_else() {
        for (label, body) in [
            ("json", &b"{\"secret\":\"value\"}"[..]),
            ("html", &b"<!doctype html><p>secret</p>"[..]),
            ("png", &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a][..]),
            ("empty", &[][..]),
            ("short", &[0x00, 0x01, 0x00][..]),
            ("lying woff2", &b"wOF2 not really a font at all"[..]),
            ("ttc", &b"ttcf\x00\x01\x00\x00\x00\x00\x00\x02"[..]),
            (
                "truncated sfnt",
                &[0x00, 0x01, 0x00, 0x00, 0x00, 0x20, 0, 0, 0, 0, 0, 0][..],
            ),
        ] {
            assert!(
                strip_font_for_shaping(body.to_vec()).is_none(),
                "{label} must fail closed"
            );
        }
    }

    #[test]
    fn strip_font_for_shaping_reproduces_the_checked_in_shaping_assets() {
        for (src, asset) in [
            ("NotoSans.ttf", "NotoSans.shaping.otf"),
            ("NotoSansMono.ttf", "NotoSansMono.shaping.otf"),
            ("noto-color-emoji.woff2", "noto-color-emoji.shaping.otf"),
        ] {
            let full = read_asset(src);
            let expected = read_asset(asset);
            let got = strip_font_for_shaping(full).expect("strips");
            assert_eq!(got, expected, "{src} -> {asset} diverged");
        }
    }

    #[test]
    fn strip_font_for_shaping_drops_colour_payload_not_just_outlines() {
        let emoji = read_asset("noto-color-emoji.woff2");
        let full = wuff::decompress_woff2(&emoji).expect("woff2");
        assert!(sfnt_has_table(&full, b"COLR"));
        assert!(sfnt_has_table(&full, b"CPAL"));
        let out = strip_font_for_shaping(emoji).expect("strips");
        for tag in [b"COLR", b"CPAL", b"CBDT", b"CBLC", b"sbix"] {
            assert!(!sfnt_has_table(&out, tag), "{:?} survived", tag);
        }
        assert!(sfnt_has_table(&out, b"cmap"));
        assert_eq!(num_glyphs(&full), num_glyphs(&out));
        assert!(
            out.len() * 8 < full.len(),
            "{} -> {}",
            full.len(),
            out.len()
        );
    }

    #[test]
    fn strip_font_for_shaping_passes_an_outline_free_face_through() {
        let full = read_asset("NotoSans.ttf");
        let once = strip_font_for_shaping(full).expect("strips");
        let twice = strip_font_for_shaping(once.clone()).expect("idempotent");
        assert_eq!(once, twice);
    }

    #[test]
    fn strip_outline_tables_keeps_gvar_without_hvar() {
        let full = read_asset("NotoSans.ttf");
        let no_hvar = strip_sfnt_tables(&full, &[*b"HVAR"]).expect("drops HVAR");
        let stripped = strip_outline_tables(&no_hvar).expect("strips");
        assert!(sfnt_has_table(&stripped, b"gvar"));
        assert!(!sfnt_has_table(&stripped, b"glyf"));
    }

    fn read_asset(name: &str) -> Vec<u8> {
        let path = crate::test_assets::engine_dir()
            .join("public/fonts")
            .join(name);
        std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
    }

    fn resolved_outlines(family: &str, style: WaveFontStyle) -> Option<bool> {
        with_wave_font_registry(|registry| {
            let id = registry.resolve(
                &[family],
                WaveGenericFamily::SansSerif,
                400.0,
                style,
                Some('A'),
            )?;
            let (bytes, _) = registry.font_data(id)?;
            Some(has_outline_tables(bytes))
        })
    }

    #[test]
    fn lazy_upgrade_swaps_faces_and_preserves_wiring() {
        reset_shared_wave_fonts();
        set_font_mode(FontMode::Lazy);
        let sans_full = read_asset("NotoSans.ttf");
        let italic_full = read_asset("NotoSans-Italic.ttf");
        let mono_full = read_asset("NotoSansMono.ttf");
        wave_populate_ua_fonts(
            UaFontBytes {
                sans: [
                    strip_outline_tables(&sans_full).expect("strip sans"),
                    strip_outline_tables(&italic_full).expect("strip italic"),
                ],
                mono: strip_outline_tables(&mono_full).expect("strip mono"),
                ..Default::default()
            },
            &NOTO_PROFILE,
        );
        assert_eq!(
            resolved_outlines("Noto Sans", WaveFontStyle::Normal),
            Some(false)
        );
        assert!(has_pending_lazy_faces());
        assert_eq!(
            pending_lazy_face_paths(),
            vec![
                "/fonts/NotoSans.ttf".to_string(),
                "/fonts/NotoSans-Italic.ttf".to_string(),
                "/fonts/NotoSansMono.ttf".to_string(),
            ]
        );
        assert!(upgrade_recorded_face("/fonts/NotoSans.ttf", sans_full));
        assert!(upgrade_recorded_face(
            "/fonts/NotoSans-Italic.ttf",
            italic_full
        ));
        assert!(upgrade_recorded_face("/fonts/NotoSansMono.ttf", mono_full));
        assert!(!has_pending_lazy_faces());
        assert_eq!(
            resolved_outlines("Noto Sans", WaveFontStyle::Normal),
            Some(true)
        );
        assert_eq!(
            resolved_outlines("Noto Sans Mono", WaveFontStyle::Normal),
            Some(true)
        );
        with_wave_font_registry(|registry| {
            assert!(registry
                .resolve(
                    &[],
                    WaveGenericFamily::SansSerif,
                    400.0,
                    WaveFontStyle::Normal,
                    Some('A')
                )
                .is_some());
        });
        set_font_mode(FontMode::Full);
        reset_shared_wave_fonts();
    }

    #[test]
    fn upgrade_rejects_unusable_bytes_and_keeps_the_record() {
        reset_shared_wave_fonts();
        set_font_mode(FontMode::Lazy);
        let sans_full = read_asset("NotoSans.ttf");
        let stripped = strip_outline_tables(&sans_full).expect("strip");
        wave_populate_ua_fonts(
            UaFontBytes {
                sans: [stripped.clone(), stripped],
                ..Default::default()
            },
            &NOTO_PROFILE,
        );
        assert!(!upgrade_recorded_face(
            "/fonts/NotoSans.ttf",
            b"garbage".to_vec()
        ));
        assert!(has_pending_lazy_faces());
        assert!(!upgrade_recorded_face("/fonts/NotoSans.ttf", Vec::new()));
        assert!(upgrade_recorded_face("/fonts/NotoSans.ttf", sans_full));
        assert!(!upgrade_recorded_face(
            "/fonts/Nope.ttf",
            read_asset("NotoSans.ttf")
        ));
        set_font_mode(FontMode::Full);
        reset_shared_wave_fonts();
    }

    #[test]
    fn fetched_font_strip_handles_every_container_and_gates_on_mode() {
        let woff2 = read_asset("NotoSansCJKsc-Regular.woff2");
        let ttf = read_asset("NotoSans.ttf");

        set_font_mode(FontMode::Full);
        assert_eq!(
            strip_fetched_font_for_session(ttf.clone(), "u", 0),
            ttf,
            "Full mode must pass bytes through untouched"
        );

        set_font_mode(FontMode::PixelFree);
        let out = strip_fetched_font_for_session(woff2.clone(), "u", 0);
        assert_ne!(out, woff2);
        assert!(!has_outline_tables(&out));
        assert!(sfnt_has_table(&out, b"cmap"));
        assert!(sfnt_has_table(&out, b"hmtx"));
        assert!(out.len() * 4 < woff2.len() * 10, "stripped stays small");
        let out = strip_fetched_font_for_session(ttf.clone(), "u", 0);
        assert!(!has_outline_tables(&out));
        assert!(sfnt_has_table(&out, b"HVAR"), "variable advances kept");
        assert_eq!(
            strip_fetched_font_for_session(b"garbage".to_vec(), "u", 0),
            b"garbage".to_vec()
        );
        assert_eq!(
            strip_fetched_font_for_session(Vec::new(), "u", 0),
            Vec::<u8>::new()
        );
        let truncated = woff2[..16].to_vec();
        assert_eq!(
            strip_fetched_font_for_session(truncated.clone(), "u", 0),
            truncated
        );

        set_font_mode(FontMode::Lazy);
        let url = "https://fonts.test/author.woff2";
        let out = strip_fetched_font_for_session(woff2.clone(), url, 0);
        assert!(!has_outline_tables(&out));
        let h = font_data_key(fx_hash_u64(&out), 0);
        assert_eq!(font_url_for_hash(h), Some(url.to_string()));
        let garbage = strip_fetched_font_for_session(b"garbage".to_vec(), "g", 0);
        let gh = font_data_key(fx_hash_u64(&garbage), 0);
        assert_eq!(font_url_for_hash(gh), None);
        set_font_mode(FontMode::Full);
    }

    #[test]
    fn an_author_face_outlives_its_page_and_the_next_page_reads_it() {
        reset_shared_wave_fonts();
        set_font_mode(FontMode::Full);
        let bytes = read_asset("NotoSans.ttf");
        assert!(register_author_face(
            "LeakProbeFont",
            400.0,
            "normal",
            bytes
        ));
        let next_page = clone_wave_font_registry();
        assert!(
            next_page
                .families_summary()
                .iter()
                .any(|family| family.name == "LeakProbeFont"),
            "the next page sees the old page's author family"
        );
        assert!(next_page
            .resolve(
                &["LeakProbeFont"],
                WaveGenericFamily::SansSerif,
                400.0,
                WaveFontStyle::Normal,
                Some('A')
            )
            .is_some());
        reset_shared_wave_fonts();

        set_font_mode(FontMode::Lazy);
        let stripped = strip_outline_tables(&read_asset("NotoSans.ttf")).expect("strips");
        assert!(register_author_face(
            "LeakLazyFont",
            400.0,
            "normal",
            stripped
        ));
        let url = "https://fonts.test/old-page.ttf";
        note_delivered_author_face(url, "LeakLazyFont", 400.0, "normal");
        assert_eq!(
            take_pending_author_upgrades(),
            vec![url.to_string()],
            "the next page reads the old page's pending upgrade URL"
        );
        set_font_mode(FontMode::Full);
        reset_shared_wave_fonts();
    }

    #[test]
    fn author_font_upgrade_swaps_family_in_place() {
        reset_shared_wave_fonts();
        set_font_mode(FontMode::Lazy);
        let full = read_asset("NotoSansMono.ttf");
        let url = "https://fonts.test/brand.ttf";
        let stripped = strip_fetched_font_for_session(full.clone(), url, 0);
        assert!(!has_outline_tables(&stripped));
        assert!(register_author_face("BrandFont", 400.0, "normal", stripped));
        note_delivered_author_face(url, "BrandFont", 400.0, "normal");
        assert_eq!(take_pending_author_upgrades(), vec![url.to_string()]);
        assert!(upgrade_author_font_face(url.to_string(), full));
        assert_eq!(
            resolved_outlines("BrandFont", WaveFontStyle::Normal),
            Some(true)
        );
        assert!(!upgrade_author_font_face(
            "https://fonts.test/nope.ttf".to_string(),
            read_asset("NotoSans.ttf"),
        ));
        set_font_mode(FontMode::Full);
        reset_shared_wave_fonts();
    }

    #[test]
    fn full_and_pixel_free_modes_never_record() {
        for mode in [FontMode::Full, FontMode::PixelFree] {
            reset_shared_wave_fonts();
            set_font_mode(mode);
            let sans = read_asset("NotoSans.ttf");
            wave_populate_ua_fonts(
                UaFontBytes {
                    sans: [
                        maybe_strip_for_session(sans.clone()),
                        maybe_strip_for_session(sans),
                    ],
                    ..Default::default()
                },
                &NOTO_PROFILE,
            );
            assert!(!has_pending_lazy_faces(), "{mode:?} must not record");
            let outlined = resolved_outlines("Noto Sans", WaveFontStyle::Normal);
            match mode {
                FontMode::Full => assert_eq!(outlined, Some(true)),
                _ => assert_eq!(outlined, Some(false)),
            }
        }
        set_font_mode(FontMode::Full);
        reset_shared_wave_fonts();
    }

    fn profile_bytes(profile: &UaFontProfile) -> UaFontBytes {
        let read = |path: &str| {
            if path.is_empty() {
                Vec::new()
            } else {
                read_asset(path.trim_start_matches("/fonts/"))
            }
        };
        UaFontBytes {
            sans: profile.sans.map(read),
            system: profile.system.map(read),
            serif: profile.serif.map(read),
            georgia: profile.georgia.map(read),
            mono: read(MONO_PATH),
        }
    }

    #[test]
    fn profile_table_names_existing_assets() {
        for profile in UA_FONT_PROFILES {
            for path in profile.paths().into_iter().filter(|p| !p.is_empty()) {
                let shaping = path.replace(".ttf", ".shaping.otf");
                for asset in [path, shaping.as_str()] {
                    read_asset(asset.trim_start_matches("/fonts/"));
                }
            }
            let json: serde_json::Value =
                serde_json::from_str(&ua_font_profile_json(profile.name)).expect("json");
            assert_eq!(json["faces"], serde_json::json!(profile.paths()));
        }
        assert_eq!(ua_font_profile_json("Noto"), "");
        assert!(!register_ua_fonts(
            read_asset("NotoSans.ttf"),
            read_asset("NotoSans-Italic.ttf"),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            "nope",
        ));
    }

    #[test]
    fn macos_profile_resolves_families_like_chrome_on_macos() {
        reset_shared_wave_fonts();
        wave_populate_ua_fonts(profile_bytes(&MACOS_PROFILE), &MACOS_PROFILE);
        with_wave_font_registry(|registry| {
            let arimo = registry.resolve(
                &["Arimo"],
                WaveGenericFamily::SansSerif,
                400.0,
                WaveFontStyle::Normal,
                Some('A'),
            );
            let arial = registry.resolve(
                &["Arial"],
                WaveGenericFamily::SansSerif,
                400.0,
                WaveFontStyle::Normal,
                Some('A'),
            );
            assert!(arimo.is_some());
            assert_eq!(arimo, arial, "Arial aliases Arimo");
            assert_eq!(
                registry.resolve(
                    &[],
                    WaveGenericFamily::SansSerif,
                    400.0,
                    WaveFontStyle::Normal,
                    Some('A'),
                ),
                arimo
            );
            assert!(
                registry
                    .resolve(
                        &["Segoe UI"],
                        WaveGenericFamily::SansSerif,
                        400.0,
                        WaveFontStyle::Normal,
                        Some('A'),
                    )
                    .is_some(),
                "unknown family falls back to a registered face"
            );
        });
        reset_shared_wave_fonts();
    }

    #[test]
    fn noto_profile_keeps_noto_sans_behind_every_sans_generic() {
        reset_shared_wave_fonts();
        wave_populate_ua_fonts(profile_bytes(&NOTO_PROFILE), &NOTO_PROFILE);
        with_wave_font_registry(|registry| {
            let sans = registry.resolve(
                &["Noto Sans"],
                WaveGenericFamily::SansSerif,
                400.0,
                WaveFontStyle::Normal,
                Some('A'),
            );
            assert!(sans.is_some());
            for generic in [
                WaveGenericFamily::SansSerif,
                WaveGenericFamily::SystemUi,
                WaveGenericFamily::Monospace,
            ] {
                assert!(registry
                    .resolve(&[], generic, 400.0, WaveFontStyle::Normal, Some('A'))
                    .is_some());
            }
        });
        reset_shared_wave_fonts();
    }

    #[test]
    fn fullwidth_marks_of_proportional_text_come_from_the_cjk_face() {
        reset_shared_wave_fonts();
        wave_populate_ua_fonts(profile_bytes(&NOTO_PROFILE), &NOTO_PROFILE);
        assert!(register_cjk_font(&read_asset(
            "NotoSansCJKsc-Regular.shaping.otf"
        )));
        with_wave_font_registry(|registry| {
            let resolve = |families: &[&str], generic, ch| {
                registry.resolve(families, generic, 400.0, WaveFontStyle::Normal, Some(ch))
            };
            let cjk = resolve(&["Kitesurf CJK SC"], WaveGenericFamily::Serif, '\u{FF5D}');
            let mono = resolve(&["Noto Sans Mono"], WaveGenericFamily::Monospace, 'a');
            assert!(cjk.is_some() && mono.is_some() && cjk != mono);
            assert_eq!(resolve(&[], WaveGenericFamily::Serif, '\u{FF5D}'), cjk);
            assert_eq!(resolve(&[], WaveGenericFamily::SansSerif, '\u{FF5B}'), cjk);
            assert_eq!(resolve(&[], WaveGenericFamily::Monospace, 'a'), mono);
        });
        reset_shared_wave_fonts();
    }

    #[test]
    fn noto_profile_always_registers_noto_serif() {
        const { assert!(!NOTO_PROFILE.serif_on_demand) };
        let json: serde_json::Value =
            serde_json::from_str(&ua_font_profile_json("noto")).expect("json");
        assert_eq!(json["serifOnDemand"], serde_json::json!(false));
        reset_shared_wave_fonts();
        wave_populate_ua_fonts(profile_bytes(&NOTO_PROFILE), &NOTO_PROFILE);
        with_wave_font_registry(|registry| {
            assert!(registry
                .resolve(
                    &["Noto Serif"],
                    WaveGenericFamily::Serif,
                    400.0,
                    WaveFontStyle::Normal,
                    Some('A'),
                )
                .is_some());
            assert!(registry
                .resolve(
                    &["Noto Sans"],
                    WaveGenericFamily::SansSerif,
                    400.0,
                    WaveFontStyle::Normal,
                    Some('A'),
                )
                .is_some());
        });
        reset_shared_wave_fonts();
    }

    #[test]
    fn lazy_upgrade_swaps_every_alias_of_a_path() {
        reset_shared_wave_fonts();
        set_font_mode(FontMode::Lazy);
        let sans_full = read_asset("Arimo.ttf");
        let italic_full = read_asset("Arimo-Italic.ttf");
        wave_populate_ua_fonts(
            UaFontBytes {
                sans: [
                    strip_outline_tables(&sans_full).expect("strip sans"),
                    strip_outline_tables(&italic_full).expect("strip italic"),
                ],
                ..Default::default()
            },
            &MACOS_PROFILE,
        );
        assert_eq!(
            pending_lazy_face_paths(),
            MACOS_PROFILE.sans.map(String::from)
        );
        let [sans_path, italic_path] = MACOS_PROFILE.sans;
        assert!(upgrade_recorded_face(sans_path, sans_full));
        assert!(upgrade_recorded_face(italic_path, italic_full));
        assert!(!has_pending_lazy_faces());
        assert_eq!(
            resolved_outlines("Arimo", WaveFontStyle::Normal),
            Some(true)
        );
        assert_eq!(
            resolved_outlines("Arial", WaveFontStyle::Normal),
            Some(true)
        );
        set_font_mode(FontMode::Full);
        reset_shared_wave_fonts();
    }

    #[test]
    fn a_family_without_its_upright_face_leaves_its_generics_on_sans() {
        reset_shared_wave_fonts();
        let full = profile_bytes(&MACOS_PROFILE);
        wave_populate_ua_fonts(
            UaFontBytes {
                sans: full.sans,
                // The uprights failed; the italic and the bold arrived.
                system: [Vec::new(), full.system[1].clone()],
                serif: [Vec::new(), full.serif[1].clone(), Vec::new()],
                ..Default::default()
            },
            &MACOS_PROFILE,
        );
        with_wave_font_registry(|registry| {
            let arimo = registry.resolve(
                &["Arimo"],
                WaveGenericFamily::SansSerif,
                400.0,
                WaveFontStyle::Normal,
                Some('A'),
            );
            assert!(arimo.is_some());
            for generic in [WaveGenericFamily::SystemUi, WaveGenericFamily::Serif] {
                assert_eq!(
                    registry.resolve(&[], generic, 400.0, WaveFontStyle::Normal, Some('A')),
                    arimo
                );
            }
        });
        reset_shared_wave_fonts();
    }

    #[test]
    fn a_rejected_author_font_face_leaves_the_alias_family_to_the_ua() {
        reset_shared_wave_fonts();
        wave_populate_ua_fonts(profile_bytes(&MACOS_PROFILE), &MACOS_PROFILE);
        let ua = resolved_outlines("Georgia", WaveFontStyle::Normal);
        assert!(ua.is_some());
        // A truncated WOFF2 registers nothing, so the UA family survives.
        assert!(!register_author_face(
            "Georgia",
            400.0,
            "normal",
            b"wOF2".to_vec()
        ));
        assert_eq!(resolved_outlines("Georgia", WaveFontStyle::Normal), ua);
        // A later valid face still takes the family.
        assert!(register_author_face(
            "Georgia",
            400.0,
            "normal",
            NOTO_SANS_TEST_BYTES.to_vec()
        ));
        assert!(resolved_outlines("Georgia", WaveFontStyle::Normal).is_some());
        reset_shared_wave_fonts();
    }

    #[test]
    fn oversized_author_face_is_refused_without_registering() {
        reset_shared_wave_fonts();
        let family = "Oversized Author Face";
        let oversized = vec![0u8; MAX_DECOMPRESSED_FONT_BYTES as usize + 1];
        assert!(!super::register_author_face(
            family, 400.0, "normal", oversized
        ));
        let key = family.to_ascii_lowercase();
        assert!(
            FONT_STATE.with(|s| s
                .author_face_keys
                .borrow()
                .iter()
                .all(|record| record.0 != key)),
            "the refused face must not be recorded"
        );
        assert_eq!(resolved_outlines(family, WaveFontStyle::Normal), None);
    }

    #[test]
    fn author_font_faces_take_cjk_and_emoji_platform_names() {
        reset_shared_wave_fonts();
        assert!(register_cjk_region_font(
            &read_asset("NotoSansCJKjp-Regular.shaping.otf"),
            "JP"
        ));
        assert!(register_emoji_font(&read_asset(
            "noto-color-emoji.shaping.otf"
        )));
        for name in ["Hiragino Sans", "Apple Color Emoji"] {
            assert!(register_author_face(
                name,
                400.0,
                "normal",
                NOTO_SANS_TEST_BYTES.to_vec()
            ));
        }
        with_wave_font_registry(|registry| {
            let names: Vec<String> = registry
                .families_summary()
                .into_iter()
                .map(|family| family.name)
                .collect();
            assert!(names.iter().any(|name| name == "Kitesurf CJK JP"));
            assert!(names.iter().any(|name| name == "Kitesurf Emoji"));
        });
        reset_shared_wave_fonts();
    }

    #[test]
    fn author_font_face_takes_a_platform_alias_family() {
        reset_shared_wave_fonts();
        set_font_mode(FontMode::Lazy);
        let sans_full = read_asset("Arimo.ttf");
        wave_populate_ua_fonts(
            UaFontBytes {
                sans: [
                    strip_outline_tables(&sans_full).expect("strip sans"),
                    strip_outline_tables(&read_asset("Arimo-Italic.ttf")).expect("strip italic"),
                ],
                ..Default::default()
            },
            &MACOS_PROFILE,
        );
        assert!(register_author_face(
            "arial",
            400.0,
            "normal",
            NOTO_SANS_TEST_BYTES.to_vec()
        ));
        assert_eq!(
            resolved_outlines("Arial", WaveFontStyle::Normal),
            Some(true)
        );
        assert_eq!(
            resolved_outlines("Helvetica", WaveFontStyle::Normal),
            Some(false)
        );
        assert!(upgrade_recorded_face(MACOS_PROFILE.sans[0], sans_full));
        assert_eq!(
            resolved_outlines("Arial", WaveFontStyle::Normal),
            Some(true)
        );
        assert_eq!(
            resolved_outlines("Helvetica", WaveFontStyle::Normal),
            Some(true)
        );
        assert!(!register_author_face(
            "Arial",
            400.0,
            "normal",
            vec![0u8; 8]
        ));
        assert!(register_author_face(
            "Roboto",
            400.0,
            "normal",
            NOTO_SANS_TEST_BYTES.to_vec()
        ));
        assert_eq!(
            resolved_outlines("Arial", WaveFontStyle::Normal),
            Some(true)
        );
        set_font_mode(FontMode::Full);
        reset_shared_wave_fonts();
    }

    #[test]
    fn latin_script_face_needs_a_profile_that_asks_for_it() {
        reset_shared_wave_fonts();
        assert!(!register_script_font(
            read_asset("NotoSans.ttf"),
            "Latn".into()
        ));
        wave_populate_ua_fonts(profile_bytes(&MACOS_PROFILE), &MACOS_PROFILE);
        UA_FONT_PROFILE.with(|c| c.set(Some(&MACOS_PROFILE)));
        assert!(register_script_font(
            read_asset("NotoSans.ttf"),
            "Latn".into()
        ));
        assert!(register_symbol_fonts(
            NOTO_SANS_SYMBOLS_TEST_BYTES.to_vec(),
            Vec::new()
        ));
        with_wave_font_registry(|registry| {
            assert!(registry
                .resolve(
                    &["Noto Sans"],
                    WaveGenericFamily::SansSerif,
                    400.0,
                    WaveFontStyle::Normal,
                    Some('A')
                )
                .is_some());
        });
        reset_shared_wave_fonts();
    }

    #[test]
    fn lazy_regional_cjk_face_upgrades_to_its_woff2_full_file() {
        reset_shared_wave_fonts();
        set_font_mode(FontMode::Lazy);
        assert!(register_cjk_region_font(
            &read_asset("NotoSansCJKjp-Regular.shaping.otf"),
            "JP"
        ));
        let path = CjkRegion::Jp.path();
        assert_eq!(pending_lazy_face_paths(), vec![path.to_string()]);
        assert_eq!(
            resolved_outlines("Hiragino Sans", WaveFontStyle::Normal),
            Some(false)
        );
        assert!(upgrade_recorded_face(
            path,
            read_asset("NotoSansCJKjp-Regular.woff2")
        ));
        assert_eq!(
            resolved_outlines("Hiragino Sans", WaveFontStyle::Normal),
            Some(true)
        );
        assert!(!has_pending_lazy_faces());
        set_font_mode(FontMode::Full);
        reset_shared_wave_fonts();
    }

    #[test]
    fn only_own_faces_without_pictures_have_an_extent_before_their_outlines_arrive() {
        reset_shared_wave_fonts();
        set_font_mode(FontMode::Lazy);
        assert!(register_cjk_region_font(
            &read_asset("NotoSansCJKjp-Regular.shaping.otf"),
            "JP"
        ));
        assert!(register_emoji_font(&read_asset(
            "noto-color-emoji.shaping.otf"
        )));
        assert!(register_author_face(
            "Own",
            400.0,
            "normal",
            read_asset("NotoSans.shaping.otf")
        ));
        let has_extent = |family: &str, ch: char| {
            with_wave_font_registry(|registry| {
                let generic = WaveGenericFamily::SansSerif;
                let id = registry
                    .resolve(&[family], generic, 400.0, WaveFontStyle::Normal, Some(ch))
                    .expect("a face");
                registry.glyph_extent(id, 1, 16.0, &[]).is_some()
            })
        };
        assert!(has_extent("Hiragino Sans", '\u{3042}'));
        assert!(!has_extent("Kitesurf Emoji", '\u{1F600}'));
        assert!(!has_extent("Own", 'A'));
        set_font_mode(FontMode::Full);
        reset_shared_wave_fonts();
    }

    #[test]
    fn emoji_registered_before_the_ua_faces_still_backs_the_generic() {
        reset_shared_wave_fonts();
        assert!(register_emoji_font(&read_asset(
            "noto-color-emoji.shaping.otf"
        )));
        wave_populate_ua_fonts(profile_bytes(&NOTO_PROFILE), &NOTO_PROFILE);
        assert!(register_math_font(read_asset("NotoSansMath.ttf")));
        with_wave_font_registry(|registry| {
            assert!(registry
                .resolve(
                    &[],
                    WaveGenericFamily::Emoji,
                    400.0,
                    WaveFontStyle::Normal,
                    Some('\u{1F600}')
                )
                .is_some());
        });
        reset_shared_wave_fonts();
    }

    #[test]
    fn default_emoji_take_the_listed_face_then_the_emoji_face_then_symbols() {
        use wave_text::fonts::FontFamilyRef;
        reset_shared_wave_fonts();
        wave_populate_ua_fonts(profile_bytes(&NOTO_PROFILE), &NOTO_PROFILE);
        assert!(register_symbol_fonts(
            NOTO_SANS_SYMBOLS_TEST_BYTES.to_vec(),
            NOTO_SANS_SYMBOLS2_TEST_BYTES.to_vec()
        ));
        assert!(register_emoji_font(&read_asset(
            "noto-color-emoji.shaping.otf"
        )));
        assert!(register_author_face(
            "Own",
            400.0,
            "normal",
            NOTO_SANS_SYMBOLS2_TEST_BYTES.to_vec()
        ));
        with_wave_font_registry(|registry| {
            let sans = FontFamilyRef::Generic(WaveGenericFamily::SansSerif);
            let own = FontFamilyRef::Named("Own");
            let emoji = FontFamilyRef::Generic(WaveGenericFamily::Emoji);
            let face = |families: &[FontFamilyRef<'_>], text: &str| {
                registry
                    .resolve_ordered_detailed_cluster(
                        families,
                        400.0,
                        WaveFontStyle::Normal,
                        100.0,
                        text,
                        Default::default(),
                    )
                    .expect("a face")
                    .id
            };
            let color = face(&[emoji], "\u{231A}\u{FE0F}");
            assert_eq!(face(&[sans], "\u{231A}"), color);
            assert_ne!(face(&[sans], "\u{231A}\u{FE0E}"), color);
            assert_ne!(face(&[own, sans], "\u{231A}"), color);
            assert_eq!(face(&[own, sans], "\u{231A}\u{FE0F}"), color);
            assert_ne!(face(&[sans], "\u{2194}"), color);
        });
        reset_shared_wave_fonts();
    }

    #[test]
    fn symbols2_registers_after_the_first_symbol_face() {
        reset_shared_wave_fonts();
        assert!(register_symbol_fonts(
            NOTO_SANS_SYMBOLS_TEST_BYTES.to_vec(),
            Vec::new()
        ));
        assert!(!register_symbol_fonts(Vec::new(), Vec::new()));
        assert!(!register_symbol_fonts(
            NOTO_SANS_SYMBOLS_TEST_BYTES.to_vec(),
            Vec::new()
        ));
        assert!(register_symbol_fonts(
            Vec::new(),
            NOTO_SANS_SYMBOLS2_TEST_BYTES.to_vec()
        ));
        assert!(!register_symbol_fonts(
            Vec::new(),
            NOTO_SANS_SYMBOLS2_TEST_BYTES.to_vec()
        ));
        with_wave_font_registry(|registry| {
            let names: Vec<String> = registry
                .families_summary()
                .into_iter()
                .map(|family| family.name)
                .collect();
            assert!(names.iter().any(|name| name == "Noto Sans Symbols"));
            assert!(names.iter().any(|name| name == "Noto Sans Symbols 2"));
        });
        reset_shared_wave_fonts();
    }

    /// The U+2100-U+2BFF codepoints the asset `name` maps to a real glyph.
    fn symbol_range_coverage(name: &str) -> std::collections::BTreeSet<u32> {
        use skrifa::{FontRef, MetadataProvider};
        let bytes = read_asset(name);
        let font = FontRef::new(&bytes).unwrap_or_else(|e| panic!("{name}: {e}"));
        font.charmap()
            .mappings()
            .filter(|(cp, gid)| (0x2100..=0x2BFF).contains(cp) && gid.to_u32() != 0)
            .map(|(cp, _)| cp)
            .collect()
    }

    /// Inclusive `(start, end)` ranges of the first `/[…]/` class after `marker` in `src`.
    fn class_ranges(src: &str, marker: &str) -> Vec<(u32, u32)> {
        let rest = src
            .split(marker)
            .nth(1)
            .unwrap_or_else(|| panic!("{marker} not found"));
        let class = &rest[rest.find("/[").expect("class") + 2..rest.find("]/").expect("class end")];
        let mut out = Vec::new();
        let mut start: Option<u32> = None;
        for part in class.split("\\u").skip(1) {
            let (hex, tail) = if let Some(inner) = part.strip_prefix('{') {
                let end = inner.find('}').expect("braced hex escape");
                (&inner[..end], &inner[end + 1..])
            } else {
                (&part[..4], &part[4..])
            };
            let cp = u32::from_str_radix(hex, 16).expect("hex escape");
            match start.take() {
                Some(from) => out.push((from, cp)),
                None if tail.ends_with('-') => start = Some(cp),
                None => out.push((cp, cp)),
            }
        }
        out
    }

    /// The codepoints of the first `/[…]/` character class after `marker` in `src`.
    fn class_codepoints(src: &str, marker: &str) -> std::collections::BTreeSet<u32> {
        class_ranges(src, marker)
            .into_iter()
            .flat_map(|(from, to)| from..=to)
            .collect()
    }

    /// Every printable codepoint mapped by any non-UA `.shaping.otf` face outside the UA profiles'
    /// guaranteed sans coverage must match `NON_LATIN_SVG`, so static `<svg><text>` never keeps an
    /// upgradeable lazy face (CJK, script, symbol, math) on its outline-free shaping file.
    /// (Emoji stays shaping-only in `registerEmojiIfNeeded` by design.)
    #[test]
    fn non_latin_svg_covers_every_lazily_fetched_face() {
        use skrifa::{FontRef, MetadataProvider};
        use std::collections::BTreeSet;

        let full_coverage = |name: &str| -> BTreeSet<u32> {
            let bytes = read_asset(name);
            let font = FontRef::new(&bytes).unwrap_or_else(|e| panic!("{name}: {e}"));
            font.charmap()
                .mappings()
                .filter(|(_, gid)| gid.to_u32() != 0)
                .map(|(cp, _)| cp)
                .collect()
        };
        let mut ua_shaping: BTreeSet<String> = ["NotoSansMono.shaping.otf".to_string()].into();
        for profile in UA_FONT_PROFILES {
            for path in profile.paths() {
                if !path.is_empty() {
                    ua_shaping.insert(
                        path.trim_start_matches("/fonts/")
                            .replace(".ttf", ".shaping.otf"),
                    );
                }
            }
        }
        let mut ua_sans: Option<BTreeSet<u32>> = None;
        for profile in UA_FONT_PROFILES {
            let sans = full_coverage(profile.sans[0].trim_start_matches("/fonts/"));
            ua_sans = Some(match ua_sans {
                Some(acc) => &acc & &sans,
                None => sans,
            });
        }
        let ua_sans = ua_sans.expect("at least one UA profile");
        let ranges = class_ranges(
            include_str!("../../../page-script/src/source-scan.ts"),
            "export const NON_LATIN_SVG =",
        );
        let in_non_latin = |cp: u32| ranges.iter().any(|&(lo, hi)| (lo..=hi).contains(&cp));

        let fonts_dir = crate::test_assets::engine_dir().join("public/fonts");
        let mut checked = 0usize;
        for entry in std::fs::read_dir(&fonts_dir).expect("read fonts dir") {
            let name = entry
                .expect("dir entry")
                .file_name()
                .to_string_lossy()
                .into_owned();
            if !name.ends_with(".shaping.otf") || ua_shaping.contains(&name) {
                continue;
            }
            checked += 1;
            let missing: Vec<String> = full_coverage(&name)
                .into_iter()
                .filter(|&cp| {
                    cp >= 0x20 && cp != 0x7F && !ua_sans.contains(&cp) && !in_non_latin(cp)
                })
                .take(12)
                .map(|cp| format!("U+{cp:04X}"))
                .collect();
            assert!(
                missing.is_empty(),
                "NON_LATIN_SVG misses glyphs in lazy face {name}: {missing:?}"
            );
        }
        assert!(
            checked >= 20,
            "expected >= 20 lazy shaping faces, checked {checked}"
        );
    }

    /// Every codepoint predicate in `dom::source_scan` must match `source-scan.ts` across all
    /// 1,114,112 Unicode codepoints so Rust and TS scans never drift.
    #[test]
    fn rust_source_scan_tables_match_ts_bit_for_bit() {
        use crate::dom::source_scan;
        let ts = include_str!("../../../page-script/src/source-scan.ts");
        let in_ranges =
            |ranges: &[(u32, u32)], cp: u32| ranges.iter().any(|&(lo, hi)| (lo..=hi).contains(&cp));

        let non_latin = class_ranges(ts, "export const NON_LATIN_SVG =");
        let emoji_bmp = class_ranges(ts, "export const EMOJI_BMP_SCAN =");
        let cjk = class_ranges(ts, "export const CJK_SCAN =");
        let cjk_jp = class_ranges(ts, "region: \"JP\",");
        let sym2 = class_ranges(ts, "export const SYMBOLS2_EXCLUSIVE =");
        let math = class_ranges(ts, "export const MATH_EXCLUSIVE =");
        let script_sets: Vec<Vec<(u32, u32)>> = source_scan::SCRIPT_TAGS
            .iter()
            .map(|tag| class_ranges(ts, &format!("tag: \"{tag}\"")))
            .collect();

        for cp in 0u32..=0x10FFFF {
            assert_eq!(
                source_scan::is_non_latin_svg(cp),
                in_ranges(&non_latin, cp),
                "NON_LATIN_SVG mismatch at U+{cp:04X}"
            );
            assert_eq!(
                source_scan::is_emoji_cp(cp),
                (0x1F000..=0x1FFFF).contains(&cp) || in_ranges(&emoji_bmp, cp),
                "EMOJI mismatch at U+{cp:04X}"
            );
            assert_eq!(
                source_scan::is_cjk_cp(cp),
                in_ranges(&cjk, cp),
                "CJK_SCAN mismatch at U+{cp:04X}"
            );
            assert_eq!(
                source_scan::is_cjk_jp_cp(cp),
                in_ranges(&cjk_jp, cp),
                "CJK_JP mismatch at U+{cp:04X}"
            );
            assert_eq!(
                source_scan::is_symbols2_exclusive(cp),
                in_ranges(&sym2, cp),
                "SYMBOLS2_EXCLUSIVE mismatch at U+{cp:04X}"
            );
            assert_eq!(
                source_scan::is_math_exclusive(cp),
                in_ranges(&math, cp),
                "MATH_EXCLUSIVE mismatch at U+{cp:04X}"
            );
            let mut want_bits = 0u32;
            for (idx, ranges) in script_sets.iter().enumerate() {
                if in_ranges(ranges, cp) {
                    want_bits |= 1u32 << idx;
                }
            }
            let got_bits = if cp == 0x10FB {
                (1 << 0) | (1 << 17)
            } else {
                source_scan::script_bits_for_cp(cp)
            };
            assert_eq!(
                got_bits, want_bits,
                "SCRIPT_RANGES mismatch at U+{cp:04X}: got {got_bits:#x}, want {want_bits:#x}"
            );
        }
    }

    /// Every codepoint accepted by `scanOutlineConsumers`'s per-group SVG scoping whitelist must
    /// be covered by the union of faces that `outlineGroups` force-loads in full mode; any other
    /// non-Latin codepoint fails safe to full mode.
    #[test]
    fn outline_groups_cover_every_lazily_fetched_face() {
        use skrifa::{FontRef, MetadataProvider};
        use std::collections::BTreeSet;

        let full_coverage = |name: &str| -> BTreeSet<u32> {
            let bytes = read_asset(name);
            let font = FontRef::new(&bytes).unwrap_or_else(|e| panic!("{name}: {e}"));
            font.charmap()
                .mappings()
                .filter(|(_, gid)| gid.to_u32() != 0)
                .map(|(cp, _)| cp)
                .collect()
        };
        let mut ua_sans: Option<BTreeSet<u32>> = None;
        for profile in UA_FONT_PROFILES {
            let sans = full_coverage(profile.sans[0].trim_start_matches("/fonts/"));
            ua_sans = Some(match ua_sans {
                Some(acc) => &acc & &sans,
                None => sans,
            });
        }
        let ua_sans = ua_sans.expect("at least one UA profile");

        let source_scan = include_str!("../../../page-script/src/source-scan.ts");
        let in_ranges =
            |ranges: &[(u32, u32)], cp: u32| ranges.iter().any(|&(lo, hi)| (lo..=hi).contains(&cp));
        let non_latin = class_ranges(source_scan, "export const NON_LATIN_SVG =");
        let scoped_sym = class_ranges(source_scan, "export const SVG_SCOPED_SYMBOLS =");
        let sym_scan = class_ranges(source_scan, "export const SYMBOL_SCAN =");
        let sym2_excl = class_ranges(source_scan, "export const SYMBOLS2_EXCLUSIVE =");
        let math_excl = class_ranges(source_scan, "export const MATH_EXCLUSIVE =");
        let cjk_scan = class_ranges(source_scan, "export const CJK_SCAN =");
        let emoji_bmp = class_ranges(source_scan, "export const EMOJI_BMP_SCAN =");
        let jp_range = class_ranges(source_scan, "region: \"JP\", range:");
        type ScriptCoverageEntry<'a> = (&'a str, Vec<(u32, u32)>, BTreeSet<u32>);
        let script_entries: Vec<ScriptCoverageEntry<'_>> = SCRIPT_FONT_ASSETS
            .iter()
            .map(|&(tag, path)| {
                let marker = format!("tag: \"{tag}\",");
                let ranges = class_ranges(source_scan, &marker);
                let cov = full_coverage(
                    &path
                        .trim_start_matches("/fonts/")
                        .replace(".ttf", ".shaping.otf"),
                );
                (tag, ranges, cov)
            })
            .collect();

        let sym1 = full_coverage("NotoSansSymbols.shaping.otf");
        let sym2 = full_coverage("NotoSansSymbols2.shaping.otf");
        let math = full_coverage("NotoSansMath.shaping.otf");
        let cjk_sc = full_coverage("NotoSansCJKsc-Regular.shaping.otf");
        let cjk_jp = full_coverage("NotoSansCJKjp-Regular.shaping.otf");
        let cjk_tc = full_coverage("NotoSansCJKtc-Regular.shaping.otf");

        let whitelisted = |cp: u32| -> bool {
            in_ranges(&scoped_sym, cp)
                || in_ranges(&cjk_scan, cp)
                || in_ranges(&jp_range, cp)
                || in_ranges(&emoji_bmp, cp)
                || script_entries.iter().any(|(_, r, _)| in_ranges(r, cp))
        };
        let covered_by_forced = |cp: u32| -> bool {
            if ua_sans.contains(&cp) {
                return true;
            }
            if in_ranges(&sym_scan, cp)
                && (sym1.contains(&cp)
                    || (in_ranges(&sym2_excl, cp) && sym2.contains(&cp))
                    || (in_ranges(&math_excl, cp) && math.contains(&cp)))
            {
                return true;
            }
            if in_ranges(&cjk_scan, cp)
                && (cjk_sc.contains(&cp) || cjk_jp.contains(&cp) || cjk_tc.contains(&cp))
            {
                return true;
            }
            if in_ranges(&jp_range, cp) && cjk_jp.contains(&cp) {
                return true;
            }
            script_entries
                .iter()
                .any(|(_, r, cov)| in_ranges(r, cp) && cov.contains(&cp))
        };

        let mut lazy_faces: Vec<String> = SCRIPT_FONT_ASSETS
            .iter()
            .map(|(_, p)| {
                p.trim_start_matches("/fonts/")
                    .replace(".ttf", ".shaping.otf")
            })
            .collect();
        lazy_faces.extend([
            "NotoSansSymbols.shaping.otf".to_string(),
            "NotoSansSymbols2.shaping.otf".to_string(),
            "NotoSansMath.shaping.otf".to_string(),
            "NotoSansCJKsc-Regular.shaping.otf".to_string(),
            "NotoSansCJKjp-Regular.shaping.otf".to_string(),
            "NotoSansCJKtc-Regular.shaping.otf".to_string(),
        ]);
        for name in &lazy_faces {
            let missing: Vec<String> = full_coverage(name)
                .into_iter()
                .filter(|&cp| {
                    cp >= 0x20
                        && cp != 0x7F
                        && !ua_sans.contains(&cp)
                        && in_ranges(&non_latin, cp)
                        && whitelisted(cp)
                        && !covered_by_forced(cp)
                })
                .take(12)
                .map(|cp| format!("U+{cp:04X}"))
                .collect();
            assert!(
                missing.is_empty(),
                "outlineGroups whitelist misses forced face for {name}: {missing:?}"
            );
        }
    }

    /// page-script fetches Noto Sans Math only for MATH_EXCLUSIVE codepoints, so the set must
    /// hold every codepoint Math maps that no face a page always has maps: the symbol faces
    /// and the faces every profile registers before layout. On-demand faces must not count.
    #[test]
    fn math_exclusive_matches_the_shipped_faces() {
        use std::collections::BTreeSet;
        let profile_always = |p: &UaFontProfile| -> BTreeSet<u32> {
            let mut set = BTreeSet::new();
            for (i, path) in p.paths().iter().enumerate() {
                // page-script fetches the serif trio (slots 4-6) only for pages that name serif.
                if path.is_empty() || (p.serif_on_demand && (4..7).contains(&i)) {
                    continue;
                }
                set.extend(symbol_range_coverage(path.trim_start_matches("/fonts/")));
            }
            set
        };
        let mut ua = UA_FONT_PROFILES.iter().map(|p| profile_always(p));
        let first = ua.next().expect("a profile");
        let mut always: BTreeSet<u32> = ua.fold(first, |acc, s| &acc & &s);
        always.extend(symbol_range_coverage("NotoSansSymbols.ttf"));
        always.extend(symbol_range_coverage("NotoSansSymbols2.ttf"));
        let want: BTreeSet<u32> = &symbol_range_coverage("NotoSansMath.ttf") - &always;
        let got = class_codepoints(
            include_str!("../../../page-script/src/source-scan.ts"),
            "export const MATH_EXCLUSIVE =",
        );
        let hex = |s: BTreeSet<u32>| {
            s.iter()
                .take(12)
                .map(|c| format!("{c:04X}"))
                .collect::<Vec<_>>()
        };
        assert!(
            got == want,
            "MATH_EXCLUSIVE drifted: missing {:?}, extra {:?}",
            hex(&want - &got),
            hex(&got - &want)
        );
    }

    #[test]
    fn math_registers_behind_the_symbol_faces_in_the_common_chain() {
        reset_shared_wave_fonts();
        assert!(register_math_font(read_asset("NotoSansMath.ttf")));
        assert!(register_symbol_fonts(
            Vec::new(),
            NOTO_SANS_SYMBOLS2_TEST_BYTES.to_vec()
        ));
        assert!(register_symbol_fonts(
            NOTO_SANS_SYMBOLS_TEST_BYTES.to_vec(),
            Vec::new()
        ));
        assert!(!register_math_font(read_asset("NotoSansMath.ttf")));
        assert!(!register_math_font(Vec::new()));
        with_wave_font_registry(|registry| {
            let names: Vec<String> = registry
                .families_summary()
                .into_iter()
                .map(|family| family.name)
                .collect();
            assert!(names.iter().any(|name| name == "Noto Sans Symbols"));
            assert!(names.iter().any(|name| name == "Noto Sans Symbols 2"));
            assert!(names.iter().any(|name| name == "Noto Sans Math"));
        });
        reset_shared_wave_fonts();
    }

    #[test]
    fn regional_cjk_faces_take_han_for_their_language_and_kana_for_jp() {
        reset_shared_wave_fonts();
        assert!(register_cjk_region_font(
            &read_asset("NotoSansCJKjp-Regular.shaping.otf"),
            "JP"
        ));
        assert!(register_cjk_font(&read_asset(
            "NotoSansCJKsc-Regular.shaping.otf"
        )));
        assert!(register_cjk_region_font(
            &read_asset("NotoSansCJKtc-Regular.shaping.otf"),
            "TC"
        ));
        assert!(!register_cjk_region_font(&[], "KR"));
        with_wave_font_registry(|registry| {
            let names: Vec<String> = registry
                .families_summary()
                .into_iter()
                .map(|family| family.name)
                .collect();
            for region in [CjkRegion::Sc, CjkRegion::Jp, CjkRegion::Tc] {
                assert!(names.iter().any(|name| name == region.chain_name()));
            }
        });
        reset_shared_wave_fonts();
    }

    fn laid_out_width(dom: &crate::DomHandle) -> f32 {
        let handle = dom.query_selector("#t").expect("query ok") as u32;
        let node = dom.resolve_node_id(handle).expect("live node");
        let doc = dom.doc_for_test().borrow();
        crate::layout::geometry::bounding_rect_for_node(&doc, node).width
    }

    #[test]
    fn stylo_font_metrics_reads_the_resolved_face() {
        reset_shared_wave_fonts();
        with_wave_font_registry_mut(|reg| {
            reg.register_font_bytes(NOTO_SANS_TEST_BYTES.to_vec(), None, Vec::new())
        })
        .expect("face registers");
        let mut font = style::properties::style_structs::Font::initial_values();
        font.font_family = style::values::computed::FontFamily::generic(
            style::values::computed::font::GenericFontFamily::SansSerif,
        )
        .clone();
        let metrics = stylo_font_metrics(
            &font,
            style::values::computed::CSSPixelLength::new(100.0),
            style::values::specified::font::QueryFontMetricsFlags::empty(),
        )
        .expect("registered face has metrics");
        let value =
            |length: Option<style::values::computed::Length>| length.expect("metric present").px();
        assert!((value(metrics.x_height) - 53.6).abs() < 0.01);
        assert!((value(metrics.cap_height) - 71.4).abs() < 0.01);
        assert!((value(metrics.zero_advance_measure) - 57.2).abs() < 0.01);
        assert!(metrics.ic_width.is_none());
        reset_shared_wave_fonts();
    }

    #[test]
    fn ch_and_font_size_adjust_follow_the_used_face_and_font_delivery() {
        reset_shared_wave_fonts();
        with_wave_font_registry_mut(|reg| {
            reg.register_font_bytes(NOTO_SANS_TEST_BYTES.to_vec(), None, Vec::new())
        })
        .expect("face registers");
        crate::style::cssom::init_style_prefs();
        let html = r#"<!DOCTYPE html><style>
            @font-face { font-family: "Late"; src: url("/late"); }
            #t { font: 25px "Late", "Noto Sans"; width: 1ch; }
            .adjust { font-family: "Noto Sans"; font-size: 1000px; }
        </style>
        <div id="t">x</div>
        <div id="ex" class="adjust" style="font-size-adjust: ex-height from-font"></div>
        <div id="cap" class="adjust" style="font-size-adjust: cap-height from-font"></div>
        <div id="ch" class="adjust" style="font-size-adjust: ch-width from-font"></div>
        <div id="ic" class="adjust" style="font-size-adjust: ic-width from-font"></div>"#;
        let dom = crate::DomHandle::new(html, "https://test.example/");
        dom.set_viewport(800, 600);
        dom.resolve_layout();
        let before = laid_out_width(&dom);
        assert!((before - 14.3).abs() < 0.01, "before load: {before}");
        assert!(
            dom.doc_for_test().borrow().stylo_font_metrics_used,
            "ch and from-font query the metrics hook"
        );
        assert!(
            dom.deliver_font_resource(1, NOTO_SANS_MONO_TEST_BYTES.to_vec(), ""),
            "the pending @font-face request accepts the bytes"
        );
        dom.resolve_layout();
        let after = laid_out_width(&dom);
        assert!((after - 15.0).abs() < 0.01, "after load: {after}");
        let adjust = |id: &str| {
            let node = dom.query_selector(id).expect("query ok") as u32;
            dom.computed_style_value(node, "font-size-adjust")
                .unwrap_or_default()
        };
        let ratio = |value: &str, prefix: &str| -> f32 {
            value
                .strip_prefix(prefix)
                .unwrap_or_else(|| panic!("unexpected {value:?}"))
                .trim()
                .parse()
                .expect("ratio parses")
        };
        assert!((ratio(&adjust("#ex"), "") - 0.536).abs() < 0.001);
        assert!((ratio(&adjust("#cap"), "cap-height ") - 0.714).abs() < 0.001);
        assert!((ratio(&adjust("#ch"), "ch-width ") - 0.572).abs() < 0.001);
        assert!((ratio(&adjust("#ic"), "ic-width ") - 1.0).abs() < 0.001);
        reset_shared_wave_fonts();
    }

    #[test]
    fn font_delivery_without_font_relative_units_skips_font_metric_restyle() {
        reset_shared_wave_fonts();
        with_wave_font_registry_mut(|reg| {
            reg.register_font_bytes(NOTO_SANS_TEST_BYTES.to_vec(), None, Vec::new())
        })
        .expect("face registers");
        crate::style::cssom::init_style_prefs();
        let html = r#"<!DOCTYPE html><style>
            @font-face { font-family: "Late"; src: url("/late"); }
            #t { font: 25px "Late", "Noto Sans"; width: 10px; }
        </style><div id="t">x</div>"#;
        let dom = crate::DomHandle::new(html, "https://test.example/");
        dom.set_viewport(800, 600);
        dom.resolve_layout();
        assert!(
            !dom.doc_for_test().borrow().stylo_font_metrics_used,
            "a document without font-relative units must not record metric use"
        );
        assert!(
            dom.deliver_font_resource(1, NOTO_SANS_MONO_TEST_BYTES.to_vec(), ""),
            "the pending @font-face request accepts the bytes"
        );
        dom.resolve_layout();
        assert!(
            !dom.doc_for_test().borrow().stylo_font_metrics_used,
            "delivering a font must not make the document restyle for metrics"
        );
        reset_shared_wave_fonts();
    }

    #[test]
    fn sand_font_metrics_match_chrome_for_noto_sans() {
        use sand::computed::{FontStyle, WritingMode};
        use sand::dom::FontMetrics as _;
        use wave_layout::sand_style::font_metrics::FontRequest;
        reset_shared_wave_fonts();
        with_wave_font_registry_mut(|reg| {
            reg.register_font_bytes(NOTO_SANS_TEST_BYTES.to_vec(), None, Vec::new())
        })
        .expect("face registers");
        let request = |writing_mode| FontRequest {
            families: &["Noto Sans"],
            size: 100.0,
            weight: 400.0,
            stretch: 100.0,
            style: FontStyle::Normal,
            writing_mode,
        };
        let horizontal = with_wave_font_registry(|registry| {
            WaveFontMetrics::new(registry).relative_metrics(request(WritingMode::HorizontalTb))
        });
        let vertical = with_wave_font_registry(|registry| {
            WaveFontMetrics::new(registry).relative_metrics(request(WritingMode::VerticalRl))
        });
        assert_eq!(horizontal, vertical);
        // Chrome headless at 100px Noto Sans: 1ch 57.1875, 1ex 53.5938, 1cap 71.3906,
        // 1ic 100, 1lh 136; letter-spacing and vertical-rl leave all five unchanged.
        let at_100px = |ratio: f32| ratio * 100.0;
        assert!((at_100px(horizontal.ch) - 57.1875).abs() < 0.02);
        assert!((at_100px(horizontal.ex) - 53.5938).abs() < 0.02);
        assert!((at_100px(horizontal.cap) - 71.3906).abs() < 0.02);
        assert!((at_100px(horizontal.ic) - 100.0).abs() < 0.02);
        assert!((at_100px(horizontal.line_height) - 136.0).abs() < 0.02);
        reset_shared_wave_fonts();
    }

    fn sand_property(dom: &crate::DomHandle, selector: &str, property: &str) -> Option<String> {
        let handle = dom.query_selector(selector).ok()? as u32;
        let node = dom.resolve_node_id(handle)?;
        let doc = dom.doc_for_test().borrow();
        let styles = doc.styles();
        let style = styles.style_for(node.index() as usize);
        styles.pool.serialize_property(style, property)
    }

    fn sand_px(dom: &crate::DomHandle, selector: &str, property: &str) -> f32 {
        let value = sand_property(dom, selector, property).expect("sand property");
        value
            .strip_suffix("px")
            .unwrap_or_else(|| panic!("not px: {value:?}"))
            .parse()
            .expect("px parses")
    }

    #[test]
    fn sand_font_relative_units_follow_chrome_and_font_delivery() {
        reset_shared_wave_fonts();
        with_wave_font_registry_mut(|reg| {
            reg.register_font_bytes(NOTO_SANS_TEST_BYTES.to_vec(), None, Vec::new())
        })
        .expect("face registers");
        crate::style::cssom::init_style_prefs();
        let html = r#"<!DOCTYPE html><style>
            @font-face { font-family: "Late"; src: url("/late"); }
            #p { font-family: "Noto Sans"; font-size: 100px; width: 1ch; height: 1ex;
                 min-width: 1cap; min-height: 1ic; max-width: 1lh; letter-spacing: 10px; }
            #c { font-size: 2ch; }
            #v { font-family: "Noto Sans"; font-size: 100px; writing-mode: vertical-rl;
                 width: 1ch; height: 1ex; }
            #late { font-family: "Late", "Noto Sans"; font-size: 100px; width: 1ch; }
        </style><div id="p"><div id="c"></div></div><div id="v"></div><div id="late"></div>"#;
        let dom = crate::DomHandle::new(html, TEST_URL);
        dom.set_viewport(800, 600);
        dom.resolve_layout();
        assert!((sand_px(&dom, "#p", "width") - 57.1875).abs() < 0.02);
        assert!((sand_px(&dom, "#p", "height") - 53.5938).abs() < 0.02);
        assert!((sand_px(&dom, "#p", "min-width") - 71.3906).abs() < 0.02);
        assert!((sand_px(&dom, "#p", "min-height") - 100.0).abs() < 0.02);
        assert!((sand_px(&dom, "#p", "max-width") - 136.0).abs() < 0.02);
        assert!((sand_px(&dom, "#c", "font-size") - 114.4).abs() < 0.05);
        assert!((sand_px(&dom, "#v", "width") - 57.1875).abs() < 0.02);
        assert!((sand_px(&dom, "#v", "height") - 53.5938).abs() < 0.02);
        assert!((sand_px(&dom, "#late", "width") - 57.1875).abs() < 0.02);
        assert!(
            dom.deliver_font_resource(1, NOTO_SANS_MONO_TEST_BYTES.to_vec(), ""),
            "the pending @font-face request accepts the bytes"
        );
        dom.resolve_layout();
        assert!((sand_px(&dom, "#late", "width") - 60.0).abs() < 0.02);
        reset_shared_wave_fonts();
    }

    const TEST_URL: &str = "https://test.example/";
    const MIXED_FACES: &str = r#"<span id="t" style="display: inline-block; font: 20px sans-serif">
        Upright <i>italic</i> <code>mono</code></span>"#;

    fn font_blobs(registry: &WaveFontRegistry) -> Vec<Blob<u8>> {
        (0..registry.len() as u32)
            .filter_map(WaveFontId::from_index)
            .filter_map(|id| registry.font_blob(id).map(|(blob, _)| blob.clone()))
            .collect()
    }

    fn shared_font_blobs() -> Vec<Blob<u8>> {
        with_wave_font_registry(font_blobs)
    }

    fn document_font_blobs(dom: &crate::DomHandle) -> Vec<Blob<u8>> {
        font_blobs(&dom.doc_for_test().borrow().text.fonts)
    }

    #[test]
    fn parsed_documents_add_no_font_bytes() {
        reset_shared_wave_fonts();
        wave_populate_ua_fonts(profile_bytes(&NOTO_PROFILE), &NOTO_PROFILE);
        let shared = shared_font_blobs();
        assert!(!shared.is_empty());
        let documents = [
            crate::DomHandle::scripted("<p>page", TEST_URL),
            crate::DomHandle::new("<p>parsed", TEST_URL),
            crate::dom::xml_document::XmlDocument::parse(b"<a/>", None, TEST_URL)
                .expect("well-formed document")
                .into_handle(),
        ];
        for dom in &documents {
            let blobs = document_font_blobs(dom);
            assert_eq!(blobs, shared);
        }
        reset_shared_wave_fonts();
    }

    #[test]
    fn author_fonts_of_one_document_leave_other_registries_unchanged() {
        reset_shared_wave_fonts();
        wave_populate_ua_fonts(profile_bytes(&NOTO_PROFILE), &NOTO_PROFILE);
        let ua = shared_font_blobs();
        let bystander = crate::DomHandle::new("<p>text", TEST_URL);
        let mut first = clone_wave_font_registry();
        let mut second = clone_wave_font_registry();
        let generation = first.generation();
        let (mono, serif) = (NOTO_SANS_MONO_TEST_BYTES, NOTO_SERIF_TEST_BYTES);
        assert!(register_delivered_font(
            &mut first,
            "First",
            mono.to_vec(),
            None
        ));
        assert!(register_delivered_font(
            &mut second,
            "Second",
            serif.to_vec(),
            None
        ));

        let has_family = |registry: &WaveFontRegistry, name: &str| {
            registry
                .families_summary()
                .iter()
                .any(|family| family.name == name)
        };
        assert!(has_family(&first, "First") && !has_family(&first, "Second"));
        assert!(has_family(&second, "Second") && !has_family(&second, "First"));
        assert_eq!(document_font_blobs(&bystander), ua);
        assert_eq!(
            bystander.doc_for_test().borrow().text.fonts.generation(),
            generation
        );

        let (first, second) = (font_blobs(&first), font_blobs(&second));
        assert_eq!(first[..ua.len()], ua[..]);
        assert_eq!(second[..ua.len()], ua[..]);
        let author_faces = [&first[ua.len()..], &second[ua.len()..]].concat();
        assert_eq!(author_faces.len(), 2);
        assert_eq!(shared_font_blobs()[ua.len()..], author_faces[..]);
        reset_shared_wave_fonts();
    }

    #[test]
    fn a_font_upgrade_keeps_one_copy_of_the_full_faces() {
        reset_shared_wave_fonts();
        set_font_mode(FontMode::Lazy);
        let paths = [NOTO_PROFILE.sans[0], NOTO_PROFILE.sans[1], MONO_PATH];
        let [sans, italic, mono] = paths.map(|path| {
            strip_outline_tables(&read_asset(path.trim_start_matches("/fonts/"))).expect("strips")
        });
        wave_populate_ua_fonts(
            UaFontBytes {
                sans: [sans, italic],
                mono,
                ..Default::default()
            },
            &NOTO_PROFILE,
        );
        let dom = crate::DomHandle::new(MIXED_FACES, TEST_URL);
        dom.set_viewport(800, 600);
        dom.resolve_layout();
        let before = laid_out_width(&dom);
        let shaping_faces: Vec<_> = shared_font_blobs().iter().map(Blob::downgrade).collect();

        for path in paths {
            let full = read_asset(path.trim_start_matches("/fonts/"));
            assert!(upgrade_recorded_face(path, full));
        }
        dom.fonts_upgraded();
        dom.resolve_layout();
        let blobs = document_font_blobs(&dom);
        assert_eq!(blobs, shared_font_blobs());
        assert!(blobs.iter().all(|blob| has_outline_tables(blob.data())));
        assert!(
            shaping_faces.iter().all(|face| face.upgrade().is_none()),
            "the replaced bytes are freed"
        );
        assert_eq!(laid_out_width(&dom), before);
        set_font_mode(FontMode::Full);
        reset_shared_wave_fonts();
    }

    #[test]
    fn text_measures_the_same_with_shared_and_with_own_font_bytes() {
        reset_shared_wave_fonts();
        SHARED_WAVE_FONTS.with(|cell| *cell.borrow_mut() = None);
        let own = make_font_context();
        assert_eq!(own.generation(), clone_wave_font_registry().generation());
        assert_ne!(font_blobs(&own), shared_font_blobs());
        let measure = |fonts: Option<WaveFontRegistry>| {
            let dom = crate::DomHandle::new(MIXED_FACES, TEST_URL);
            if let Some(fonts) = fonts {
                dom.doc_for_test().borrow_mut().text.fonts = fonts;
            }
            dom.set_viewport(800, 600);
            dom.resolve_layout();
            laid_out_width(&dom)
        };
        let shared_width = measure(None);
        assert!(shared_width > 0.0);
        assert_eq!(shared_width, measure(Some(own)));
        reset_shared_wave_fonts();
    }
}
