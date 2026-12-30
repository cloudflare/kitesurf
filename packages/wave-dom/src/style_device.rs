//! Stylo prefs, cached UA sheets and device or media-data construction.
use crate::stylo_bridge;
use crate::ua_css;
use crate::{
    AllowImportRules, MediaFeatures, MediaList, Origin, QuirksMode, Rc, ServoArc, SharedRwLock,
    Stylesheet, Url, UrlExtraData, Viewport,
};
use style::device::Device;
use style::media_queries::MediaType;
use style::shared_lock::SharedRwLockReadGuard;
use style::stylesheets::CssRule;

/// Install every Stylo pref the engine relies on, once per process. The canonical copy:
/// `wave-dom`'s documents, the bridge and the host all call this one.
pub fn init_style_prefs() {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        stylo_static_prefs::set_pref!("layout.css.basic-shape-shape.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.progress-function.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.text-indent-keywords.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.backdrop-filter.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.content.alt-text.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.corner-shape.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.contain.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.counters.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.nth-child-of.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.has-selector.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.color-mix-multi-color.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.container-queries.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.font-variations.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.font-size-adjust.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.light-dark.images.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.tree-counting-functions.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.anchor-positioning.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.font-synthesis.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.font-variant-caps.all-values.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.font-variant-emoji.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.hyphens.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.text-autospace.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.text-combine-upright.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.text-emphasis.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.text-wrap-style.balance.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.svg-properties.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.transform-box.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.display-webkit-box.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.filter-urls.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.flexbox-balance.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.writing-mode.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.writing-mode.sideways.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.writing-mode.text-orientation.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.grid-template-subgrid-value.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.appearance.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.appearance-base.enabled", true);
        stylo_static_prefs::set_pref!("dom.select.customizable_select.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.text-overflow.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.zoom.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.word-break.break-word.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.background-clip.text.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.webkit-text-fill-color.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.at-scope.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.starting-style-at-rules.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.style-queries.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.columns.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.masking.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.overscroll-behavior.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.scroll-behavior.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.text-underline-position.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.text-decoration-inset.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.ruby.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.display-ruby.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.text-box.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.scrollbar-styling.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.forced-color-adjust.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.math-properties.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.motion-path.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.view-transitions.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.scroll-driven-animations.enabled", true);
    });
}

pub(super) struct CachedUaSheets {
    pub(super) lock: SharedRwLock,
    pub(super) base: ServoArc<Stylesheet>,
    pub(super) scripting: ServoArc<Stylesheet>,
    pub(super) quirks: ServoArc<Stylesheet>,
}

thread_local! {
    // Every document takes the lock of these sheets, and a rule change writes under it. Tests run
    // side by side on threads, where one lock for all of them would make those writes panic.
    static UA_SHEETS: Rc<CachedUaSheets> = Rc::new(CachedUaSheets::parse());
}

pub(super) fn cached_ua_sheets() -> Rc<CachedUaSheets> {
    UA_SHEETS.with(Rc::clone)
}

impl CachedUaSheets {
    fn parse() -> Self {
        let lock = SharedRwLock::new();
        let url = Url::parse("about:ua").expect("static URL must parse");
        let build = |css: &str| {
            let sheet = Stylesheet::from_str(
                css,
                UrlExtraData::from(url.clone()),
                Origin::UserAgent,
                ServoArc::new(lock.wrap(style::media_queries::MediaList::empty())),
                lock.clone(),
                None,
                None,
                QuirksMode::NoQuirks,
                AllowImportRules::No,
            );
            ServoArc::new(sheet)
        };
        let base = build(ua_css::HTML_UA_CSS);
        let scripting_css = format!(
            "@namespace url(http://www.w3.org/1999/xhtml);\n{}",
            ua_css::SCRIPTING_UA_CSS
        );
        let scripting = build(&scripting_css);
        let quirks = build(ua_css::QUIRKS_UA_CSS);
        Self {
            lock,
            base,
            scripting,
            quirks,
        }
    }
}

pub(super) fn make_media_data(
    viewport: Viewport,
    quirks_mode: QuirksMode,
    print_media: bool,
    dark_scheme: bool,
    features: MediaFeatures,
) -> style::device::servo::MediaData {
    let media_type = if print_media {
        MediaType::print()
    } else {
        MediaType::screen()
    };
    let prefers_color_scheme = if dark_scheme {
        style::queries::values::PrefersColorScheme::Dark
    } else {
        style::queries::values::PrefersColorScheme::Light
    };
    let prefers_contrast = match features.contrast {
        sand::dom::PrefersContrast::NoPreference => {
            style::queries::values::PrefersContrast::NoPreference
        }
        sand::dom::PrefersContrast::More => style::queries::values::PrefersContrast::More,
        sand::dom::PrefersContrast::Less => style::queries::values::PrefersContrast::Less,
        sand::dom::PrefersContrast::Custom => style::queries::values::PrefersContrast::Custom,
    };
    let prefers_reduced_motion = if features.reduced_motion {
        style::queries::values::PrefersReducedMotion::Reduce
    } else {
        style::queries::values::PrefersReducedMotion::NoPreference
    };
    style::device::servo::MediaData {
        media_type,
        viewport_size: euclid::Size2D::new(viewport.width, viewport.height),
        device_size: euclid::Size2D::new(
            viewport.width * viewport.hidpi_scale,
            viewport.height * viewport.hidpi_scale,
        ),
        device_pixel_ratio: euclid::Scale::new(viewport.hidpi_scale),
        quirks_mode,
        prefers_color_scheme,
        prefers_contrast,
        prefers_reduced_motion,
        prefers_reduced_transparency:
            style::queries::values::PrefersReducedTransparency::NoPreference,
        primary_pointer_capabilities: style::servo::media_features::PointerCapabilities::FINE
            | style::servo::media_features::PointerCapabilities::HOVER,
        all_pointer_capabilities: style::servo::media_features::PointerCapabilities::FINE
            | style::servo::media_features::PointerCapabilities::HOVER,
    }
}

/// The Sand media environment that a Stylo device describes, for readers moved before it.
pub(super) fn sand_media_env(device: &Device) -> sand::dom::DefaultMediaEnv {
    let data = device.media_data();
    let media_type = if data.media_type == MediaType::print() {
        sand::dom::MediaType::Print
    } else {
        sand::dom::MediaType::Screen
    };
    let contrast = match data.prefers_contrast {
        style::queries::values::PrefersContrast::NoPreference => {
            sand::dom::PrefersContrast::NoPreference
        }
        style::queries::values::PrefersContrast::More => sand::dom::PrefersContrast::More,
        style::queries::values::PrefersContrast::Less => sand::dom::PrefersContrast::Less,
        style::queries::values::PrefersContrast::Custom => sand::dom::PrefersContrast::Custom,
    };
    sand::dom::DefaultMediaEnv {
        width: data.viewport_size.width,
        height: data.viewport_size.height,
        dpr: data.device_pixel_ratio.0,
        media_type,
        dark: data.prefers_color_scheme == style::queries::values::PrefersColorScheme::Dark,
        reduced_motion: data.prefers_reduced_motion
            == style::queries::values::PrefersReducedMotion::Reduce,
        contrast,
        ..Default::default()
    }
}

pub(super) fn media_list_matches(
    list: &MediaList,
    device: &Device,
    quirks_mode: QuirksMode,
    guard: &SharedRwLockReadGuard,
) -> bool {
    let custom = style::stylesheets::CustomMediaMap::default();
    let mut evaluator = style::stylesheets::CustomMediaEvaluator::new(&custom, guard);
    list.evaluate(device, quirks_mode, &mut evaluator)
}

pub(super) fn sheet_conditional_rules_need_epoch(
    sheet: &Stylesheet,
    guard: &SharedRwLockReadGuard,
    old_device: &Device,
    new_device: &Device,
    quirks_mode: QuirksMode,
) -> bool {
    let sheet_media = sheet.media.read_with(guard);
    let contents = sheet.contents.read_with(guard);
    let rules = contents.rules(guard);
    if !sheet_media.is_empty() {
        let old_matches = media_list_matches(sheet_media, old_device, quirks_mode, guard);
        let new_matches = media_list_matches(sheet_media, new_device, quirks_mode, guard);
        if old_matches != new_matches {
            return rules
                .iter()
                .any(|rule| !crate::rule_change::is_judged(rule, guard));
        }
        if !new_matches {
            return false;
        }
    }
    rules_media_changed_need_epoch(rules, guard, old_device, new_device, quirks_mode)
}

fn rules_media_changed_need_epoch(
    rules: &[CssRule],
    guard: &SharedRwLockReadGuard,
    old_device: &Device,
    new_device: &Device,
    quirks_mode: QuirksMode,
) -> bool {
    for rule in rules {
        if let CssRule::Media(media_rule) = rule {
            let media_queries = media_rule.media_queries.read_with(guard);
            let old_matches = media_list_matches(media_queries, old_device, quirks_mode, guard);
            let new_matches = media_list_matches(media_queries, new_device, quirks_mode, guard);
            let children = media_rule.rules.read_with(guard);
            if old_matches != new_matches {
                if children
                    .0
                    .iter()
                    .any(|child| !crate::rule_change::is_judged(child, guard))
                {
                    return true;
                }
            } else if new_matches
                && rules_media_changed_need_epoch(
                    &children.0,
                    guard,
                    old_device,
                    new_device,
                    quirks_mode,
                )
            {
                return true;
            }
        } else if rules_media_changed_need_epoch(
            rule.children(guard),
            guard,
            old_device,
            new_device,
            quirks_mode,
        ) {
            return true;
        }
    }
    false
}

pub(super) fn make_stylo_device(
    viewport: Viewport,
    quirks_mode: QuirksMode,
    print_media: bool,
    dark_scheme: bool,
    features: MediaFeatures,
) -> Device {
    let media_data = make_media_data(viewport, quirks_mode, print_media, dark_scheme, features);
    let initial = style::properties::ComputedValues::initial_values_with_font_override(
        style::properties::style_structs::Font::initial_values(),
    );
    Device::new(
        initial,
        Box::new(stylo_bridge::WaveFontMetricsProvider),
        Box::from("Submit"),
        (0x9e37_79b9_7f4a_7c15, 0xbf58_476d_1ce4_e5b9),
        media_data,
    )
}
