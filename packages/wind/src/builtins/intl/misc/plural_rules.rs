// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Intl.PluralRules` selection and resolved options.

use super::super::formatter::{self, choice, locale_matcher, state_fields};
use super::super::{
    BRAND_PLURAL_RULES, Host, LocaleId, Receiver, ResolvedOptions, add_method,
    canonicalize_locale_list, finish_instance, get_option_number, install_intl_class, join_fields,
    make_array_owned, options_object, parsed_locale, requested_parts, split_fields, with_receiver,
};
use crate::builtins::{R, arg, err, sval, to_num, with_roots};
use crate::error::ErrorKind;
use crate::value::Value;
use crate::vm::Vm;

state_fields!(Config {
    locale: String = locale, kind: &'static str = kind,
    compact_display: &'static str = compact_display,
    notation: &'static str = options.notation, mode: &'static str = options.limits.mode,
    priority: &'static str = options.limits.priority,
    trailing_zero: &'static str = options.limits.trailing_zero,
    min_int: u32 = options.limits.min_int, min_frac: u32 = options.limits.min_frac,
    max_frac: u32 = options.limits.max_frac, min_sig: u32 = options.limits.min_sig,
    max_sig: u32 = options.limits.max_sig, increment: u32 = options.limits.increment,
    compact_auto: bool = options.compact_auto
} build Self {
    locale, kind, compact_display,
    options: PluralOptions {
        notation,
        limits: Limits {
            min_int, min_frac, max_frac, min_sig, max_sig, increment, mode, priority, trailing_zero
        },
        compact_auto
});
fn plural_rules_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    with_receiver(
        vm,
        host,
        this,
        plural_rules_ctor,
        "PluralRules",
        false,
        |vm, host, receiver| plural_rules_init(vm, host, receiver, args),
    )
}

fn plural_rules_init(vm: &mut Vm, host: Host<'_>, receiver: Receiver, args: &[Value]) -> R<Value> {
    let locales = canonicalize_locale_list(vm, host, arg(args, 0))?;
    let options = options_object(vm, arg(args, 1))?;
    locale_matcher(vm, host, options)?;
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
    if max_frac < min_frac {
        return Err(err(ErrorKind::RangeError, "invalid fraction digits"));
    }
    let has_fraction = min_frac_option.is_some() || max_frac_option.is_some();
        )
    } else {
        (0, 0)
    };
    }
    let parsed = requested_parts(&locales);
}

fn plural_select_method(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let number = to_num(vm, host, arg(args, 0))?;
}
fn plural_select_range(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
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
}
fn plural_resolved(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    with_roots(vm, |vm| {
        let out = ResolvedOptions::new(vm);
        out.text(vm, "locale", &config.locale)?;
        out.text(vm, "type", config.kind)?;
        out.text(vm, "notation", config.options.notation)?;
            out.text(vm, "compactDisplay", config.compact_display)?;
        }
        out.number(vm, "minimumIntegerDigits", limits.min_int)?;
            out.number(vm, "minimumSignificantDigits", limits.min_sig)?;
            out.number(vm, "maximumSignificantDigits", limits.max_sig)?;
        } else {
            out.number(vm, "minimumFractionDigits", limits.min_frac)?;
            out.number(vm, "maximumFractionDigits", limits.max_frac)?;
        }
            let value = sval(vm, category);
            vm.root_temp(value);
            values.push(value);
        }
        let array = make_array_owned(vm, values)?;
        vm.root_temp(array);
        out.value(vm, "pluralCategories", array)?;
        out.number(vm, "roundingIncrement", limits.increment)?;
        out.text(vm, "roundingMode", limits.mode)?;
        out.text(vm, "roundingPriority", limits.priority)?;
        out.text(vm, "trailingZeroDisplay", limits.trailing_zero)?;
        Ok(out.finish())
    })
}
#[inline(never)]
pub(in super::super) fn install_plural_rules(vm: &mut Vm, intl: Value) {
    install_intl_class(vm, intl, "PluralRules", plural_rules_ctor, 0, |vm, pv| {
        add_method(vm, pv, "select", plural_select_method, 1);
        add_method(vm, pv, "selectRange", plural_select_range, 2);
        add_method(vm, pv, "resolvedOptions", plural_resolved, 0);
    });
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
