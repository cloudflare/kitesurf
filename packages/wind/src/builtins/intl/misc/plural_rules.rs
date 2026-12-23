// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Intl.PluralRules` selection and resolved options.

use std::rc::Rc;

use super::super::formatter::{self, choice, word};
use super::super::number_format::decimal::Limits;
use super::super::parts::constant;
use super::super::{
    BRAND_PLURAL_RULES, DEFAULT_LOCALE, Host, LocaleId, add_method, canonicalize_locale_list,
    canonicalize_tag, finish_instance, get_option_number, install_constructor, make_array_owned,
    new_object, object_proto, options_object, parsed_locale, receiver_for_call, set_data_prop,
};
use super::plural_data::{Rules, range_table, select_range};
use super::plural_operands::PluralOptions;
use super::supported_locales_of_common;
use crate::builtins::{R, arg, err, sval, to_num, with_roots};
use crate::error::ErrorKind;
use crate::value::Value;
use crate::vm::Vm;

/// What the constructor found out. `compact_display` is empty without compact notation.
/// The text of all this is the state of the object.
struct Config {
    locale: String,
    kind: &'static str,
    compact_display: &'static str,
    options: PluralOptions,
}

impl Config {
    fn encode(&self) -> String {
        let (options, limits) = (&self.options, &self.options.limits);
        format!(
            "{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}:{}:{}:{}:{}:{}:{}",
            self.locale,
            self.kind,
            self.compact_display,
            options.notation,
            limits.mode,
            limits.priority,
            limits.trailing_zero,
            limits.min_int,
            limits.min_frac,
            limits.max_frac,
            limits.min_sig,
            limits.max_sig,
            limits.increment,
            u32::from(options.compact_auto),
        )
    }

    fn decode(state: &str) -> Self {
        let mut fields = state.split('\u{1f}');
        let mut next = || fields.next().unwrap_or_default();
        let locale = next().to_owned();
        let (kind, compact_display, notation) = (word(next()), word(next()), word(next()));
        let (mode, priority, trailing_zero) = (word(next()), word(next()), word(next()));
        let mut numbers = next().split(':').map(|number| number.parse().unwrap_or(0));
        let mut next = || numbers.next().unwrap_or(0);
        let limits = Limits {
            min_int: next(),
            min_frac: next(),
            max_frac: next(),
            min_sig: next(),
            max_sig: next(),
            increment: next(),
            mode,
            priority,
            trailing_zero,
        };
        Self {
            locale,
            kind,
            compact_display,
            options: PluralOptions {
                notation,
                limits,
                compact_auto: next() == 1,
            },
        }
    }
}

/// Everything that `select` needs. The rules of a language are text, and to find and split that
/// text takes longer than to apply the rules.
struct PluralRules {
    config: Config,
    locale: Rc<LocaleId>,
    rules: Rules,
    ranges: &'static [u8],
}

impl PluralRules {
    fn read(state: &str) -> Self {
        let config = Config::decode(state);
        let locale = parsed_locale(&config.locale);
        let region = locale.region.as_deref().unwrap_or("");
        Self {
            rules: Rules::new(&locale.language, region, config.kind == "ordinal"),
            ranges: range_table(&locale.language),
            config,
            locale,
        }
    }

    fn of(vm: &mut Vm, host: Host<'_>, this: Value) -> R<Rc<Self>> {
        formatter::resolved(vm, host, this, BRAND_PLURAL_RULES, Self::read)
    }

    fn select(&self, number: f64) -> &'static str {
        self.config
            .options
            .select(&self.rules, &self.locale, number)
    }
}

fn plural_rules_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let receiver = receiver_for_call(vm, host, this, plural_rules_ctor, "PluralRules", false)?;
    let locales = canonicalize_locale_list(vm, host, arg(args, 0))?;
    let options = options_object(vm, arg(args, 1))?;
    let _matcher = choice(vm, host, options, "localeMatcher", &["lookup", "best fit"])?;
    let kind = choice(vm, host, options, "type", &["cardinal", "ordinal"])?.unwrap_or("cardinal");
    let notation = choice(vm, host, options, "notation", formatter::NOTATIONS)?;
    let notation = notation.unwrap_or("standard");
    let compact_display = choice(vm, host, options, "compactDisplay", &["short", "long"])?;
    let min_int = get_option_number(vm, host, options, "minimumIntegerDigits", 1.0, 21.0)?
        .map_or(1, |v| v as u32);
    let min_frac_option =
        get_option_number(vm, host, options, "minimumFractionDigits", 0.0, 100.0)?;
    let max_frac_option =
        get_option_number(vm, host, options, "maximumFractionDigits", 0.0, 100.0)?;
    let min_frac = min_frac_option.map_or(0, |v| v as u32);
    let max_frac = max_frac_option.map_or(3, |v| v as u32);
    let min_sig = get_option_number(vm, host, options, "minimumSignificantDigits", 1.0, 21.0)?;
    let max_sig = get_option_number(vm, host, options, "maximumSignificantDigits", 1.0, 21.0)?;
    let increment = get_option_number(vm, host, options, "roundingIncrement", 1.0, 5000.0)?
        .map_or(1, |v| v as u32);
    let mode = choice(vm, host, options, "roundingMode", formatter::ROUNDING_MODES)?;
    let priorities = formatter::ROUNDING_PRIORITIES;
    let priority = choice(vm, host, options, "roundingPriority", priorities)?.unwrap_or("auto");
    let trailing_zeros = formatter::TRAILING_ZEROS;
    let trailing_zero = choice(vm, host, options, "trailingZeroDisplay", trailing_zeros)?;
    if max_frac < min_frac {
        return Err(err(ErrorKind::RangeError, "invalid fraction digits"));
    }
    let has_significant = min_sig.is_some() || max_sig.is_some();
    let has_fraction = min_frac_option.is_some() || max_frac_option.is_some();
    let compact_auto =
        notation == "compact" && !has_significant && !has_fraction && priority == "auto";
    let (min_sig, max_sig) = if has_significant {
        (
            min_sig.unwrap_or(1.0) as u32,
            max_sig.unwrap_or(21.0) as u32,
        )
    } else if compact_auto {
        (1, 2)
    } else if priority != "auto" {
        (1, 21)
    } else {
        (0, 0)
    };
    if max_sig < min_sig {
        return Err(err(ErrorKind::RangeError, "invalid significant digits"));
    }
    let requested = locales.first().map_or(DEFAULT_LOCALE, String::as_str);
    let parsed = canonicalize_tag(requested).unwrap_or_default();
    let config = Config {
        locale: super::super::resolved_locale_id(&parsed).to_string(),
        kind,
        compact_display: match notation {
            "compact" => compact_display.unwrap_or("short"),
            _ => "",
        },
        options: PluralOptions {
            notation,
            limits: Limits {
                min_int,
                min_frac,
                max_frac,
                min_sig,
                max_sig,
                increment,
                mode: mode.unwrap_or("halfExpand"),
                priority: if compact_auto {
                    "morePrecision"
                } else {
                    priority
                },
                trailing_zero: trailing_zero.unwrap_or("auto"),
            },
            compact_auto,
        },
    };
    finish_instance(vm, receiver, BRAND_PLURAL_RULES, &config.encode())
}

fn plural_select_method(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let plural = PluralRules::of(vm, host, this)?;
    let number = to_num(vm, host, arg(args, 0))?;
    Ok(constant(vm, plural.select(number)))
}
fn plural_select_range(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let plural = PluralRules::of(vm, host, this)?;
    let start_value = arg(args, 0);
    let end_value = arg(args, 1);
    if start_value.is_undefined() || end_value.is_undefined() {
        return Err(err(ErrorKind::TypeError, "selectRange requires two values"));
    }
    let start = to_num(vm, host, start_value)?;
    let end = to_num(vm, host, end_value)?;
    if start.is_nan() || end.is_nan() {
        return Err(err(ErrorKind::RangeError, "selectRange cannot accept NaN"));
    }
    let category = select_range(plural.ranges, plural.select(start), plural.select(end));
    Ok(constant(vm, category))
}
fn plural_resolved(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let plural = PluralRules::of(vm, host, this)?;
    let config = &plural.config;
    let limits = &config.options.limits;
    with_roots(vm, |vm| {
        let id = new_object(vm, object_proto(vm));
        let object = Value::from_object(id);
        vm.root_temp(object);
        let put = |vm: &mut Vm, name: &str, text: &str| -> R<()> {
            let value = sval(vm, text);
            vm.root_temp(value);
            set_data_prop(vm, object, name, value)
        };
        let put_number = |vm: &mut Vm, name: &str, number: u32| -> R<()> {
            set_data_prop(vm, object, name, Value::from_i32(number as i32))
        };
        put(vm, "locale", &config.locale)?;
        put(vm, "type", config.kind)?;
        put(vm, "notation", config.options.notation)?;
        if !config.compact_display.is_empty() {
            put(vm, "compactDisplay", config.compact_display)?;
        }
        put_number(vm, "minimumIntegerDigits", limits.min_int)?;
        if limits.min_sig > 0 {
            put_number(vm, "minimumSignificantDigits", limits.min_sig)?;
            put_number(vm, "maximumSignificantDigits", limits.max_sig)?;
        } else {
            put_number(vm, "minimumFractionDigits", limits.min_frac)?;
            put_number(vm, "maximumFractionDigits", limits.max_frac)?;
        }
        let mut values = Vec::new();
        for category in plural.rules.categories() {
            let value = sval(vm, category);
            vm.root_temp(value);
            values.push(value);
        }
        let array = make_array_owned(vm, values)?;
        vm.root_temp(array);
        set_data_prop(vm, object, "pluralCategories", array)?;
        put_number(vm, "roundingIncrement", limits.increment)?;
        put(vm, "roundingMode", limits.mode)?;
        put(vm, "roundingPriority", limits.priority)?;
        put(vm, "trailingZeroDisplay", limits.trailing_zero)?;
        Ok(object)
    })
}
pub(in super::super) fn install_plural_rules(vm: &mut Vm, intl: Value) {
    let proto = crate::builtins::alloc_proto(vm, object_proto(vm));
    vm.root_temp(Value::from_object(proto));
    let ctor = install_constructor(vm, intl, "PluralRules", plural_rules_ctor, proto, 0);
    super::super::define_proto_constructor(vm, proto, ctor);
    let pv = Value::from_object(proto);
    add_method(vm, pv, "select", plural_select_method, 1);
    add_method(vm, pv, "selectRange", plural_select_range, 2);
    add_method(vm, pv, "resolvedOptions", plural_resolved, 0);
    add_method(
        vm,
        ctor,
        "supportedLocalesOf",
        supported_locales_of_common,
        1,
    );
    super::super::define_to_string_tag(vm, proto, "Intl.PluralRules");
}

#[cfg(test)]
mod tests {
    fn eval(source: &str) -> String {
        crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
    }

    #[test]
    fn plural_rules_match_cldr_categories_and_ranges() {
        assert_eq!(
            eval(
                "(function(){var v=[0,1,2,3,5,11,21,1.5];return v.map(function(n){return new Intl.PluralRules('ru').select(n)}).join(',')})()"
            ),
            "many,one,few,few,many,many,one,other"
        );
        assert_eq!(
            eval(
                "(function(){return ['ru','en','ar','fr','pt-PT'].map(function(l){return l+':'+new Intl.PluralRules(l).resolvedOptions().pluralCategories.join('+')}).join('|')})()"
            ),
            "ru:one+few+many+other|en:one+other|ar:zero+one+two+few+many+other|fr:one+many+other|pt-PT:one+many+other"
        );
        assert_eq!(
            eval(
                "(function(){return new Intl.PluralRules('en',{type:'ordinal'}).resolvedOptions().pluralCategories.join('+')})()"
            ),
            "one+two+few+other"
        );
        assert_eq!(
            eval(
                "(function(){var p=new Intl.PluralRules('ru');return [p.selectRange(1,2),p.selectRange(2,1),p.selectRange(1,1),new Intl.PluralRules('en').selectRange(1,1),new Intl.PluralRules('en',{type:'ordinal'}).selectRange(1,2)].join('|')})()"
            ),
            "few|one|one|other|other"
        );
    }

    #[test]
    fn plural_rules_operands_follow_number_format_options() {
        let cases = [
            (
                "(function(){var p=new Intl.PluralRules('ru',{minimumFractionDigits:1});return [1,1.5,2].map(function(n){return p.select(n)}).join(',')})()",
                "other,other,other",
            ),
            (
                "(function(){var p=new Intl.PluralRules('ru',{minimumSignificantDigits:3});return [1,10,100].map(function(n){return p.select(n)}).join(',')})()",
                "other,other,many",
            ),
            (
                "(function(){var p=new Intl.PluralRules('ru',{trailingZeroDisplay:'stripIfInteger',minimumFractionDigits:2});return [1,1.5,2].map(function(n){return p.select(n)}).join(',')})()",
                "one,other,few",
            ),
            (
                "(function(){var p=new Intl.PluralRules('en',{type:'ordinal',maximumFractionDigits:0});return [1.1,2.2,3.3].map(function(n){return p.select(n)}).join(',')})()",
                "one,two,few",
            ),
            (
                "(function(){var p=new Intl.PluralRules('ru',{notation:'scientific',maximumFractionDigits:0});return [9.9,99.9,0.99,0.099].map(function(n){return p.select(n)}).join(',')})()",
                "many,many,one,other",
            ),
            (
                "(function(){var p=new Intl.PluralRules('fr',{notation:'compact'});return [999,999.5,999500,1000000].map(function(n){return p.select(n)}).join(',')})()",
                "other,other,many,many",
            ),
            (
                "(function(){var p=new Intl.PluralRules('ru',{roundingPriority:'lessPrecision',minimumFractionDigits:1,maximumFractionDigits:1,maximumSignificantDigits:2});return [1,1.2,12.34].map(function(n){return p.select(n)}).join(',')})()",
                "other,other,many",
            ),
        ];
        for (source, expected) in cases {
            assert_eq!(eval(source), expected, "{source}");
        }
    }

    #[test]
    fn plural_rules_feed_consumers() {
        assert_eq!(
            eval(
                "(function(){return new Intl.RelativeTimeFormat('pl',{numeric:'always'}).format(21,'second')+'|'+new Intl.RelativeTimeFormat('pl',{numeric:'always'}).format(5,'second')})()"
            ),
            "za 21 sekund|za 5 sekund"
        );
        assert_eq!(
            eval(
                "(function(){return new Intl.NumberFormat('de',{notation:'compact',compactDisplay:'long'}).format(1000000)+'|'+new Intl.NumberFormat('de',{notation:'compact',compactDisplay:'long'}).format(2000000)})()"
            ),
            "1 Million|2 Millionen"
        );
        assert_eq!(
            eval(
                "(function(){return new Intl.NumberFormat('en',{style:'unit',unit:'meter',unitDisplay:'long'}).format(1)+'|'+new Intl.NumberFormat('en',{style:'unit',unit:'meter',unitDisplay:'long'}).format(2)})()"
            ),
            "1 meter|2 meters"
        );
    }

    #[test]
    fn plural_rules_handle_extreme_exponents() {
        let rows = [
            ("new Intl.PluralRules('en').select('1e1000000000')", "other"),
            (
                "new Intl.PluralRules('en').select('1e-1000000000')",
                "other",
            ),
            (
                "new Intl.PluralRules('en',{notation:'scientific'}).select('1e310')",
                "other",
            ),
            ("new Intl.PluralRules('en').select(1)", "one"),
        ];
        for (source, expected) in rows {
            assert_eq!(eval(source), expected, "{source}");
        }
    }
}
