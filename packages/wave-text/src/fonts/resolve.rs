// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Font resolution, fallback chains and family aliases.

use icu_properties::props::{EmojiPresentation, Script};
use icu_properties::{CodePointMapData, CodePointSetData, PropertyNamesLong, PropertyNamesShort};
use smallvec::SmallVec;

use super::match_score::{normalize_style, sanitize_weight};
use super::registry::normalized_language;
use super::{
    FontFamilyRef, FontId, FontRegistry, FontResolveOptions, FontStyle, GenericFamily,
    RegisteredFont, ResolvedFont, LANGUAGE_TAG_BUF_BYTES,
};

const SYNTHETIC_BOLD_THRESHOLD: f32 = 600.0;

impl FontRegistry {
    /// Resolve a CSS family list, generic fallback and optional character.
    pub fn resolve(
        &self,
        families: &[&str],
        generic: GenericFamily,
        weight: f32,
        style: FontStyle,
        ch: Option<char>,
    ) -> Option<FontId> {
        self.resolve_detailed(families, generic, weight, style, 100.0, ch)
            .map(|resolved| resolved.id)
    }

    /// Resolve a face plus CSS synthesis flags for stretch, style, weight and character.
    pub fn resolve_detailed(
        &self,
        families: &[&str],
        generic: GenericFamily,
        weight: f32,
        style: FontStyle,
        stretch: f32,
        ch: Option<char>,
    ) -> Option<ResolvedFont> {
        let mut ordered: SmallVec<[FontFamilyRef<'_>; 8]> =
            SmallVec::with_capacity(families.len() + 1);
        ordered.extend(families.iter().map(|family| FontFamilyRef::Named(family)));
        ordered.push(FontFamilyRef::Generic(generic));
        self.resolve_core(
            &ordered,
            weight,
            style,
            stretch,
            ch,
            FontResolveOptions::default(),
        )
    }

    /// Resolve an ordered CSS family list mixing named families and generic families.
    pub fn resolve_ordered_detailed(
        &self,
        families: &[FontFamilyRef<'_>],
        weight: f32,
        style: FontStyle,
        stretch: f32,
        ch: Option<char>,
    ) -> Option<ResolvedFont> {
        self.resolve_ordered_detailed_with_options(
            families,
            weight,
            style,
            stretch,
            ch,
            FontResolveOptions::default(),
        )
    }

    /// Resolve an ordered family list with language and emoji-presentation context.
    fn resolve_ordered_detailed_with_options(
        &self,
        families: &[FontFamilyRef<'_>],
        weight: f32,
        style: FontStyle,
        stretch: f32,
        ch: Option<char>,
        options: FontResolveOptions<'_>,
    ) -> Option<ResolvedFont> {
        self.resolve_core(families, weight, style, stretch, ch, options)
    }

    /// Shared family resolution for every public entry point.
    fn resolve_core(
        &self,
        families: &[FontFamilyRef<'_>],
        weight: f32,
        style: FontStyle,
        stretch: f32,
        ch: Option<char>,
        options: FontResolveOptions<'_>,
    ) -> Option<ResolvedFont> {
        let count = self.len();
        if count == 0 {
            return None;
        }
        if count == 1 {
            return self.single_font_resolved(weight, style, ch);
        }
        let mut selected = None;
        if options.emoji_presentation == Some(true) {
            if let Some(name) = self.generic_families[GenericFamily::Emoji as usize].as_deref() {
                selected = self.best_in_family(name, weight, style, stretch, ch);
            }
        }
        if selected.is_none() {
            for family in families {
                let name = match family {
                    FontFamilyRef::Named(name) => Some(*name),
                    FontFamilyRef::Generic(generic) => {
                        self.generic_families[*generic as usize].as_deref()
                    }
                };
                let Some(name) = name else { continue };
                if let Some(id) = self.best_in_family(name, weight, style, stretch, ch) {
                    selected = Some(id);
                    break;
                }
            }
        }
        selected = selected.or_else(|| self.implicit_fallback(ch, weight, style, stretch, options));
        let face = selected.or_else(|| self.best_across_registered(weight, style, stretch, ch));
        face.and_then(|id| self.resolved_from_id(id, weight, style))
    }

    /// Resolve an ordered family list for one grapheme cluster of `text`.
    pub fn resolve_ordered_detailed_cluster(
        &self,
        families: &[FontFamilyRef<'_>],
        weight: f32,
        style: FontStyle,
        stretch: f32,
        text: &str,
        options: FontResolveOptions<'_>,
    ) -> Option<ResolvedFont> {
        let mut ch = text
            .chars()
            .find(|ch| !matches!(*ch, '\u{FE0E}' | '\u{FE0F}'));
        let mut options = options;
        if text.is_empty() {
            ch = None;
        } else {
            // A default emoji without a selector leaves it open: the listed families draw it first.
            let asks = crate::shape::emoji_presentation_for_text(text);
            let is_open = !asks && ch.is_some_and(is_default_emoji) && !text.contains('\u{FE0E}');
            options.emoji_presentation = (!is_open).then_some(asks);
        }
        self.resolve_ordered_detailed_with_options(families, weight, style, stretch, ch, options)
    }

    fn implicit_fallback(
        &self,
        ch: Option<char>,
        weight: f32,
        style: FontStyle,
        stretch: f32,
        options: FontResolveOptions<'_>,
    ) -> Option<FontId> {
        if options.emoji_presentation.is_none() && ch.is_some_and(is_default_emoji) {
            let emoji = self.generic_families[GenericFamily::Emoji as usize].as_deref();
            let face = emoji.and_then(|name| self.best_in_family(name, weight, style, stretch, ch));
            if face.is_some() {
                return face;
            }
        }
        let language_families = self.language_fallback_families(ch, options.language);
        if let Some(id) = self.fallback_in_list(language_families, weight, style, stretch, ch) {
            return Some(id);
        }
        let script_families = self.script_fallback_families(ch);
        let latin = ch.is_some_and(is_latin_script);
        if !latin {
            if let Some(id) = self.fallback_in_list(script_families, weight, style, stretch, ch) {
                return Some(id);
            }
        }
        // A face for symbols may have a percent sign or an asterisk, but text takes the one of a
        // face that has letters too.
        if ch.is_some_and(|ch| ch.is_ascii_graphic()) {
            let text_face = self.fallback_families.iter().find_map(|name| {
                self.best_in_family(name, weight, style, stretch, Some('a'))?;
                self.best_in_family(name, weight, style, stretch, ch)
            });
            if text_face.is_some() {
                return text_face;
            }
        }
        let skip_emoji = options.emoji_presentation == Some(false);
        if let Some(id) = self.fallback_in_list_filtered(
            &self.fallback_families,
            weight,
            style,
            stretch,
            ch,
            skip_emoji,
        ) {
            return Some(id);
        }
        if latin {
            return self.fallback_in_list(script_families, weight, style, stretch, ch);
        }
        None
    }

    fn single_font_resolved(
        &self,
        weight: f32,
        style: FontStyle,
        ch: Option<char>,
    ) -> Option<ResolvedFont> {
        let (index, face) = self
            .fonts
            .iter()
            .enumerate()
            .find(|(_, face)| face.active)?;
        if !self.covers(index, ch) {
            return None;
        }
        let id = FontId::from_index(index as u32)?;
        Some(ResolvedFont {
            id,
            weight: sanitize_weight(weight).clamp(face.weight_min, face.weight_max),
            synthetic_bold: weight >= SYNTHETIC_BOLD_THRESHOLD
                && face.weight_max < SYNTHETIC_BOLD_THRESHOLD,
            synthetic_oblique: synthetic_oblique_for(face, style),
        })
    }

    fn resolved_from_id(&self, id: FontId, weight: f32, style: FontStyle) -> Option<ResolvedFont> {
        let face = self.active_font(id)?;
        Some(ResolvedFont {
            id,
            weight: sanitize_weight(weight).clamp(face.weight_min, face.weight_max),
            synthetic_bold: weight >= SYNTHETIC_BOLD_THRESHOLD
                && face.weight_max < SYNTHETIC_BOLD_THRESHOLD,
            synthetic_oblique: synthetic_oblique_for(face, style),
        })
    }

    pub(super) fn active_font(&self, id: FontId) -> Option<&RegisteredFont> {
        self.fonts
            .get(id.index() as usize)
            .filter(|font| font.active)
    }

    fn fallback_in_list(
        &self,
        families: &[String],
        weight: f32,
        style: FontStyle,
        stretch: f32,
        ch: Option<char>,
    ) -> Option<FontId> {
        self.fallback_in_list_filtered(families, weight, style, stretch, ch, false)
    }

    fn fallback_in_list_filtered(
        &self,
        families: &[String],
        weight: f32,
        style: FontStyle,
        stretch: f32,
        ch: Option<char>,
        skip_emoji: bool,
    ) -> Option<FontId> {
        let emoji_family = skip_emoji
            .then(|| self.generic_families[GenericFamily::Emoji as usize].as_deref())
            .flatten()
            .filter(|emoji| {
                self.generic_families[GenericFamily::SansSerif as usize]
                    .as_deref()
                    .is_none_or(|sans| !emoji.eq_ignore_ascii_case(sans))
            });
        families
            .iter()
            .filter(|name| !emoji_family.is_some_and(|emoji| name.eq_ignore_ascii_case(emoji)))
            .find_map(|name| self.best_in_family(name, weight, style, stretch, ch))
    }

    fn script_fallback_families(&self, ch: Option<char>) -> &[String] {
        let Some(ch) = ch else {
            return &[];
        };
        let script = CodePointMapData::<Script>::new().get(ch);
        let short = PropertyNamesShort::new().get(script).unwrap_or("");
        let long = PropertyNamesLong::new().get(script).unwrap_or("");
        for (key, families) in &self.script_fallbacks {
            if key.eq_ignore_ascii_case(short) || key.eq_ignore_ascii_case(long) {
                return families;
            }
        }
        &[]
    }

    pub(super) fn language_fallback_families(
        &self,
        ch: Option<char>,
        language: Option<&str>,
    ) -> &[String] {
        let (Some(ch), Some(language)) = (ch, language) else {
            return &[];
        };
        let trimmed = language.trim();
        let mut buf = [0u8; LANGUAGE_TAG_BUF_BYTES];
        let Some(language) = normalized_language(trimmed, &mut buf) else {
            return &[];
        };
        if language.is_empty() {
            return &[];
        }
        let script = CodePointMapData::<Script>::new().get(ch);
        let short = PropertyNamesShort::new().get(script).unwrap_or("");
        let long = PropertyNamesLong::new().get(script).unwrap_or("");
        for (script_key, lang_key, families) in &self.language_fallbacks {
            if !(script_key.eq_ignore_ascii_case(short) || script_key.eq_ignore_ascii_case(long)) {
                continue;
            }
            if language == lang_key.as_str()
                || language
                    .strip_prefix(lang_key.as_str())
                    .is_some_and(|rest| rest.starts_with('-'))
            {
                return families;
            }
        }
        &[]
    }

    pub(super) fn resolve_family_alias<'a>(&'a self, family: &str) -> Option<&'a str> {
        let mut current = self
            .family_aliases
            .iter()
            .rev()
            .find(|entry| entry.alias_lower.eq_ignore_ascii_case(family))
            .map(|entry| entry.target.as_str())?;
        for _ in 0..16 {
            let next = self
                .family_aliases
                .iter()
                .rev()
                .find(|entry| entry.alias_lower.eq_ignore_ascii_case(current))
                .map(|entry| entry.target.as_str());
            let Some(next) = next else {
                break;
            };
            current = next;
        }
        Some(current)
    }
}

fn is_default_emoji(ch: char) -> bool {
    !ch.is_ascii() && CodePointSetData::new::<EmojiPresentation>().contains(ch)
}

fn is_latin_script(ch: char) -> bool {
    let script = CodePointMapData::<Script>::new().get(ch);
    let short = PropertyNamesShort::new().get(script).unwrap_or("");
    let long = PropertyNamesLong::new().get(script).unwrap_or("");
    short.eq_ignore_ascii_case("Latn") || long.eq_ignore_ascii_case("Latin")
}

fn synthetic_oblique_for(font: &RegisteredFont, requested: FontStyle) -> bool {
    if requested == FontStyle::Normal {
        return false;
    }
    match font.slant_range {
        Some((min, max)) => match normalize_style(requested) {
            FontStyle::Oblique(angle) => angle < min || angle > max,
            FontStyle::Italic => max <= 0.0,
            FontStyle::Normal => false,
        },
        None => font.style == FontStyle::Normal,
    }
}
