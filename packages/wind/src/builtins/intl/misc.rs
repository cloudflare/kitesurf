// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Collator`, `PluralRules`, `ListFormat`, `RelativeTimeFormat`, `Segmenter`,
//! `DisplayNames`, and `DurationFormat`.

mod collator;
mod display_names;
mod duration;
mod list_format;
mod locale_data;
mod plural_data;
mod plural_operands;
mod plural_rules;
mod relative_time_format;
mod segmenter;

pub(super) use collator::install_collator;
pub(super) use display_names::install_display_names;
pub(super) use duration::{DURATION_UNITS, duration_fractional_text, duration_values};
pub(super) use list_format::{install_list_format, list_parts};
pub(super) use plural_data::Rules;
pub(super) use plural_operands::PluralOptions;
pub(super) use locale_data::{
    calendars_for_locale, canonicalize_grandfathered_variants, collations_for_locale,
    hour_cycles_for_locale, maximize_id, minimize_id, numbering_systems_for_locale,
    week_info_for_locale, zones_for_region,
};
pub(super) use plural_rules::install_plural_rules;
pub(super) use relative_time_format::install_relative_time_format;
pub(super) use segmenter::install_segmenter;

use super::{
    Host, canonicalize_locale_list, get_option_enum, make_array_owned, options_object, split_fields,
};
use crate::builtins::{R, arg, sval, with_roots};
use crate::value::Value;
use crate::vm::Vm;

fn split_state(text: &str) -> Vec<String> {
    split_fields(text)
}
fn supported_locales_of_common(
    vm: &mut Vm,
    host: Host<'_>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let requested = canonicalize_locale_list(vm, host, arg(args, 0))?;
    let options = options_object(vm, arg(args, 1))?;
    let _matcher = get_option_enum(vm, host, options, "localeMatcher", &["lookup", "best fit"])?;
    let supported: Vec<String> = requested
        .into_iter()
        .filter(|tag| tag.split('-').next() != Some("zxx"))
        .collect();
    with_roots(vm, |vm| {
        let mut values = Vec::with_capacity(supported.len());
        for tag in supported {
            let value = sval(vm, &tag);
            vm.root_temp(value);
            values.push(value);
        }
        make_array_owned(vm, values)
    })
}
fn valid_numbering(value: &str) -> bool {
    !value.is_empty()
        && value.split('-').all(|part| {
            (3..=8).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_alphanumeric())
        })
}
fn resolved_with_numbering(parsed: &super::LocaleId, numbering_system: &str) -> String {
    let mut locale = super::resolved_locale_id(parsed);
    if parsed.keyword("nu").is_some() && parsed.keyword("nu").as_deref() != Some(numbering_system) {
        locale.remove_keyword("nu");
    }
    locale.to_string()
}

pub(super) fn install(vm: &mut Vm, intl: Value) {
    install_collator(vm, intl);
    install_plural_rules(vm, intl);
    install_list_format(vm, intl);
    install_relative_time_format(vm, intl);
    install_segmenter(vm, intl);
    install_display_names(vm, intl);
    super::number_format::install_duration_format(vm, intl);
}

#[cfg(test)]
mod tests {
    use crate::eval_fresh;
    fn eval(source: &str) -> String {
        eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
    }
    fn catches(source: &str) -> String {
        eval(&format!(
            "(function(){{ try {{ {source}; return 'none'; }} catch (e) {{ return e.name; }} }})()"
        ))
    }
    #[test]
    fn intl_namespace_and_canonical_locales() {
        assert_eq!(
            eval("Object.getPrototypeOf(Intl) === Object.prototype"),
            "true"
        );
        assert_eq!(eval("Intl[Symbol.toStringTag]"), "Intl");
        assert_eq!(
            eval("Object.prototype.toString.call(Intl)"),
            "[object Intl]"
        );
        assert_eq!(eval("Intl.getCanonicalLocales('DE-de').join(',')"), "de-DE");
        assert_eq!(
            eval("Intl.getCanonicalLocales('cmn-hans-cn').join(',')"),
            "zh-Hans-CN"
        );
        assert_eq!(
            eval("Intl.getCanonicalLocales(['en-US','en-us']).join('|')"),
            "en-US"
        );
        assert_eq!(
            eval("Intl.getCanonicalLocales('sl-ROZAJ-BISKE-1994')[0]"),
            "sl-1994-biske-rozaj"
        );
        assert_eq!(
            eval("Intl.getCanonicalLocales('en-u-ca-gregory-ca-buddhist')[0]"),
            "en-u-ca-gregory"
        );
        assert_eq!(
            eval("Intl.getCanonicalLocales([new Intl.Locale('en-gb')])[0]"),
            "en-GB"
        );
        assert_eq!(catches("Intl.getCanonicalLocales('en-us-')"), "RangeError");
        assert_eq!(
            catches("Intl.getCanonicalLocales('x-private')"),
            "RangeError"
        );
        assert_eq!(catches("Intl.getCanonicalLocales([null])"), "TypeError");
        assert_eq!(
            eval("Intl.supportedValuesOf('calendar').includes('gregory')"),
            "true"
        );
        assert_eq!(catches("Intl.supportedValuesOf('units')"), "RangeError");
    }
    #[test]
    fn canonical_locales_length_uses_fuel() {
        let mut engine = crate::Engine::new().expect("engine");
        engine.realm_mut().vm.reset_fuel(1_000);
        let error = engine
            .eval_script("Intl.getCanonicalLocales({length: 4294967295})")
            .expect_err("length fuel");
        assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
    }
    #[test]
    fn locale_object_behavior() {
        assert_eq!(
            eval(
                "new Intl.Locale('de-latn-de-fonipa-1996-u-ca-gregory-co-phonebk-hc-h23-kf-true-kn-false-nu-latn').toString()"
            ),
            "de-Latn-DE-1996-fonipa-u-ca-gregory-co-phonebk-hc-h23-kf-kn-false-nu-latn"
        );
        assert_eq!(
            eval(
                "var l = new Intl.Locale('en-US', {calendar: 'gregory', numberingSystem: 'latn'}); [l.language, l.region, l.calendar, l.numberingSystem].join('|')"
            ),
            "en|US|gregory|latn"
        );
        assert_eq!(
            eval("new Intl.Locale('en').maximize().toString()"),
            "en-Latn-US"
        );
        assert_eq!(
            eval("new Intl.Locale('en-Latn-US').minimize().toString()"),
            "en"
        );
        assert_eq!(
            eval("new Intl.Locale('und-Thai').maximize().toString()"),
            "th-Thai-TH"
        );
        assert_eq!(
            eval("new Intl.Locale('zh-Hant').minimize().toString()"),
            "zh-TW"
        );
        assert_eq!(
            eval("new Intl.Locale('en', {numeric: true}).toString()"),
            "en-u-kn"
        );
        assert_eq!(
            eval("new Intl.Locale('en', {numeric: false}).numeric"),
            "false"
        );
        assert_eq!(eval("new Intl.Locale('en').getCalendars()[0]"), "gregory");
        assert_eq!(eval("new Intl.Locale('en').getWeekInfo().firstDay"), "7");
        assert_eq!(catches("new Intl.Locale('en-us-')"), "RangeError");
        assert_eq!(catches("new Intl.Locale(true)"), "TypeError");
        assert_eq!(
            catches("new Intl.Locale('en', {hourCycle: 'h99'})"),
            "RangeError"
        );
    }
    #[test]
    fn collator_plural_list_relative_segmenter_display_duration() {
        assert_eq!(
            eval("['B','a','C'].sort(new Intl.Collator('en').compare).join('')"),
            "aBC"
        );
        assert_eq!(
            eval("new Intl.Collator('en',{sensitivity:'base'}).compare('a','A')"),
            "0"
        );
        assert_eq!(
            eval("new Intl.Collator('en').resolvedOptions().usage"),
            "sort"
        );
        assert_eq!(eval("new Intl.PluralRules('en').select(1)"), "one");
        assert_eq!(eval("new Intl.PluralRules('en').select(2)"), "other");
        assert_eq!(
            eval("new Intl.PluralRules('en',{type:'ordinal'}).select(3)"),
            "few"
        );
        assert_eq!(
            eval("new Intl.PluralRules('en').resolvedOptions().pluralCategories.join(',')"),
            "one,other"
        );
        assert_eq!(
            eval("new Intl.ListFormat('en').format(['a','b','c'])"),
            "a, b, and c"
        );
        assert_eq!(
            eval("new Intl.ListFormat('en',{style:'short'}).format(['a','b'])"),
            "a & b"
        );
        assert_eq!(
            eval("new Intl.ListFormat('en',{type:'unit',style:'narrow'}).format(['a','b'])"),
            "a b"
        );
        assert_eq!(
            eval("new Intl.ListFormat('en').formatToParts(['a','b']).map(p=>p.type).join(',')"),
            "element,literal,element"
        );
        assert_eq!(
            eval("new Intl.RelativeTimeFormat('en-US').format(2,'day')"),
            "in 2 days"
        );
        assert_eq!(
            eval("new Intl.RelativeTimeFormat('en-US').format(-1,'day')"),
            "1 day ago"
        );
        assert_eq!(
            eval("new Intl.RelativeTimeFormat('en-US',{numeric:'auto'}).format(1,'day')"),
            "tomorrow"
        );
        assert_eq!(
            eval("new Intl.RelativeTimeFormat('en-US').resolvedOptions().numeric"),
            "always"
        );
        assert_eq!(
            eval(
                "Array.from(new Intl.Segmenter('en',{granularity:'grapheme'}).segment('ab')).map(s=>s.segment).join('|')"
            ),
            "a|b"
        );
        assert_eq!(
            eval(
                "new Intl.Segmenter('en',{granularity:'word'}).segment('hi there').containing(1).segment"
            ),
            "hi"
        );
        assert_eq!(
            eval("new Intl.Segmenter('en').resolvedOptions().granularity"),
            "grapheme"
        );
        assert_eq!(
            eval("new Intl.DisplayNames('en',{type:'language'}).of('en')"),
            "English"
        );
        assert_eq!(
            eval("new Intl.DisplayNames('en',{type:'region'}).of('US')"),
            "United States"
        );
        assert_eq!(
            eval("new Intl.DisplayNames('en',{type:'currency'}).of('USD')"),
            "US dollars"
        );
        assert_eq!(
            eval("new Intl.DisplayNames('en',{type:'calendar',fallback:'none'}).of('gregory')"),
            "gregory"
        );
        assert_eq!(
            eval("new Intl.DisplayNames('en',{type:'dateTimeField'}).of('weekday')"),
            "weekday"
        );
        assert_eq!(catches("new Intl.DisplayNames('en',{})"), "TypeError");
        assert_eq!(
            eval("new Intl.DurationFormat('en',{style:'short'}).format({hours:2, minutes:3})"),
            "2 hr, 3 min"
        );
        assert_eq!(
            eval("new Intl.DurationFormat('en').resolvedOptions().style"),
            "short"
        );
    }
    #[test]
    fn date_time_format_behavior() {
        assert_eq!(
            eval("new Intl.DateTimeFormat('en-US',{timeZone:'UTC',dateStyle:'short'}).format(0)"),
            "1/1/70"
        );
        assert_eq!(
            eval("new Intl.DateTimeFormat('en-US',{timeZone:'UTC',timeStyle:'short'}).format(0)"),
            "12:00 AM"
        );
        assert_eq!(
            eval(
                "new Intl.DateTimeFormat('en-US',{timeZone:'UTC',year:'numeric',month:'long',day:'numeric'}).format(0)"
            ),
            "January 1, 1970"
        );
        assert_eq!(
            eval(
                "new Intl.DateTimeFormat('en-US',{timeZone:'UTC',minute:'numeric',second:'numeric'}).format(31000)"
            ),
            "00:31"
        );
        assert_eq!(
            eval(
                "new Intl.DateTimeFormat('en-US',{timeZone:'UTC',fractionalSecondDigits:2,minute:'numeric',second:'numeric'}).format(1234)"
            ),
            "00:01.23"
        );
        assert_eq!(
            eval("new Intl.DateTimeFormat('en-US',{timeZone:'utc'}).resolvedOptions().timeZone"),
            "UTC"
        );
        assert_eq!(
            eval("new Intl.DateTimeFormat('en-US',{timeZone:'+03'}).resolvedOptions().timeZone"),
            "+03:00"
        );
        assert_eq!(
            catches("new Intl.DateTimeFormat('en',{timeZone:'invalid'})"),
            "RangeError"
        );
        assert_eq!(
            catches("new Intl.DateTimeFormat('en',{dateStyle:'short',year:'numeric'})"),
            "TypeError"
        );
        assert_eq!(
            eval(
                "new Intl.DateTimeFormat('en-US',{timeZone:'UTC',year:'numeric'}).formatToParts(0).map(p=>p.type).join(',')"
            ),
            "year"
        );
        assert_eq!(
            eval(
                "new Intl.DateTimeFormat('en-US',{hour:'numeric',hour12:false}).resolvedOptions().hourCycle"
            ),
            "h23"
        );
    }

    #[test]
    fn locale_compare_collator_slot_is_hidden() {
        let rows: &[(&str, &str)] = &[
            (
                "Object.getOwnPropertyNames(String.prototype).filter(function(k){return k.charCodeAt(0)===0}).length",
                "0",
            ),
            (
                "Object.prototype.hasOwnProperty.call(String.prototype,\"\\u0000ksIntlCollator\")",
                "false",
            ),
            (
                "typeof String.prototype.localeCompare+'|'+String.prototype.localeCompare.length+'|'+String.prototype.localeCompare.name+'|'+('a'.localeCompare('b')<0)",
                "function|1|localeCompare|true",
            ),
            (
                "(function(){var saved=Intl.Collator;Object.defineProperty(Intl,'Collator',{get:function(){throw new Error('tainted')},configurable:true});try{return [String.prototype.localeCompare.call('a','b')<0, 'a'.localeCompare('b','en-US')<0].join('|')}finally{Object.defineProperty(Intl,'Collator',{value:saved,writable:true,enumerable:false,configurable:true})}})()",
                "true|true",
            ),
            (
                "(function(){var r=[];for(var m of ['trim','slice','toUpperCase','localeCompare']){try{String.prototype[m].call(null);r.push('none')}catch(e){r.push(e.name)}}return r.join(',')})()",
                "TypeError,TypeError,TypeError,TypeError",
            ),
            (
                "(function(){try{String.prototype.localeCompare.call(undefined,'a');return 'none'}catch(e){return e.name}})()",
                "TypeError",
            ),
        ];
        for (source, expected) in rows {
            assert_eq!(eval(source), *expected, "{source}");
        }
    }

    #[test]
    fn intl_constructors_read_new_target_prototype_first() {
        let rows: &[(&str, &str)] = &[
            (
                "var log=[]; var nt=(function(){}).bind(null); Object.defineProperty(nt,'prototype',{get:function(){log.push('proto'); return Intl.NumberFormat.prototype;}}); Reflect.construct(Intl.NumberFormat,['en',{get style(){log.push('style'); return 'decimal';}}],nt); log.join()",
                "proto,style",
            ),
            (
                "var log=[]; var nt=(function(){}).bind(null); Object.defineProperty(nt,'prototype',{get:function(){log.push('proto'); return Intl.Locale.prototype;}}); Reflect.construct(Intl.Locale,[{toString:function(){log.push('tag'); return 'en';}},{get language(){log.push('opt'); return 'fr';}}],nt); log.join()",
                "proto,tag,opt",
            ),
            (
                "var log=[]; var nt=(function(){}).bind(null); Object.defineProperty(nt,'prototype',{get:function(){log.push('proto'); return Intl.Collator.prototype;}}); Reflect.construct(Intl.Collator,['en',{get usage(){log.push('opt'); return 'sort';}}],nt); log.join()",
                "proto,opt",
            ),
            (
                "var custom=new Proxy(new Function(),{get:function(t,k){if(k==='prototype') throw new Error('boom'); return t[k];}}); try{Reflect.construct(Intl.DisplayNames,[],custom); 'no'}catch(e){e.message}",
                "boom",
            ),
            (
                "new Intl.NumberFormat('en') instanceof Intl.NumberFormat",
                "true",
            ),
            (
                "Intl.NumberFormat('en') instanceof Intl.NumberFormat",
                "true",
            ),
            (
                "var nt=(function(){}).bind(null); Object.defineProperty(nt,'prototype',{get:function(){return Array.prototype;}}); Object.getPrototypeOf(Reflect.construct(Intl.NumberFormat,['en'],nt))===Array.prototype",
                "true",
            ),
        ];
        for (source, expected) in rows {
            assert_eq!(eval(source), *expected, "{source}");
        }
    }
    #[test]
    fn time_zone_names_are_case_insensitive_members() {
        let rows = [
            ("america/new_york", Some("America/New_York")),
            ("Etc/GMT+5", Some("Etc/GMT+5")),
            ("UTC", Some("UTC")),
            ("+05:30", Some("+05:30")),
            ("US/Pacific", Some("US/Pacific")),
            ("asia/kolkata", Some("Asia/Kolkata")),
            ("asia/calcutta", Some("Asia/Calcutta")),
            ("gmt", Some("GMT")),
            ("europe/lisbon", Some("Europe/Lisbon")),
            ("Foo", None),
            ("Invalid/Zone", None),
            ("America/Nowhere", None),
        ];
        for (zone, expected) in rows {
            let source = format!(
                "new Intl.DateTimeFormat('en',{{timeZone:'{zone}'}}).resolvedOptions().timeZone"
            );
            match expected {
                Some(value) => assert_eq!(eval(&source), value, "{zone}"),
                None => assert_eq!(
                    catches(&format!(
                        "new Intl.DateTimeFormat('en',{{timeZone:'{zone}'}})"
                    )),
                    "RangeError",
                    "{zone}"
                ),
            }
        }
    }
    #[test]
    fn locale_option_read_order_matches_v8() {
        assert_eq!(
            eval(
                "var log=[]; var p=new Proxy({}, {get:function(t,k){ log.push(String(k)); return undefined; }}); new Intl.Locale('en', p); log.join(',')"
            ),
            "language,script,region,variants,calendar,collation,firstDayOfWeek,hourCycle,caseFirst,numeric,numberingSystem"
        );
        assert_eq!(
            eval("new Intl.Locale('en', {firstDayOfWeek: 'mon', hourCycle: 'h23'}).toString()"),
            "en-u-fw-mon-hc-h23"
        );
    }
    #[test]
    fn collator_and_plural_resolved_options_match_v8() {
        let rows: &[(&str, &str)] = &[
            (
                "JSON.stringify(new Intl.Collator('en').resolvedOptions())",
                r#"{"locale":"en","usage":"sort","sensitivity":"variant","ignorePunctuation":false,"collation":"default","numeric":false,"caseFirst":"false"}"#,
            ),
            (
                "JSON.stringify(new Intl.Collator('en',{numeric:true,caseFirst:'upper'}).resolvedOptions())",
                r#"{"locale":"en","usage":"sort","sensitivity":"variant","ignorePunctuation":false,"collation":"default","numeric":true,"caseFirst":"upper"}"#,
            ),
            (
                "JSON.stringify(new Intl.Collator('en',{usage:'search',sensitivity:'base',ignorePunctuation:true,caseFirst:'lower'}).resolvedOptions())",
                r#"{"locale":"en","usage":"search","sensitivity":"base","ignorePunctuation":true,"collation":"default","numeric":false,"caseFirst":"lower"}"#,
            ),
            (
                "JSON.stringify(new Intl.PluralRules('en').resolvedOptions())",
                r#"{"locale":"en","type":"cardinal","notation":"standard","minimumIntegerDigits":1,"minimumFractionDigits":0,"maximumFractionDigits":3,"pluralCategories":["one","other"],"roundingIncrement":1,"roundingMode":"halfExpand","roundingPriority":"auto","trailingZeroDisplay":"auto"}"#,
            ),
            (
                "JSON.stringify(new Intl.PluralRules('en',{type:'ordinal',minimumIntegerDigits:3,minimumFractionDigits:2,maximumFractionDigits:5,roundingMode:'ceil',trailingZeroDisplay:'stripIfInteger'}).resolvedOptions())",
                r#"{"locale":"en","type":"ordinal","notation":"standard","minimumIntegerDigits":3,"minimumFractionDigits":2,"maximumFractionDigits":5,"pluralCategories":["one","two","few","other"],"roundingIncrement":1,"roundingMode":"ceil","roundingPriority":"auto","trailingZeroDisplay":"stripIfInteger"}"#,
            ),
            (
                "JSON.stringify(new Intl.PluralRules('en',{minimumSignificantDigits:2}).resolvedOptions())",
                r#"{"locale":"en","type":"cardinal","notation":"standard","minimumIntegerDigits":1,"minimumSignificantDigits":2,"maximumSignificantDigits":21,"pluralCategories":["one","other"],"roundingIncrement":1,"roundingMode":"halfExpand","roundingPriority":"auto","trailingZeroDisplay":"auto"}"#,
            ),
            (
                "JSON.stringify(new Intl.PluralRules('en',{roundingPriority:'morePrecision'}).resolvedOptions())",
                r#"{"locale":"en","type":"cardinal","notation":"standard","minimumIntegerDigits":1,"minimumSignificantDigits":1,"maximumSignificantDigits":21,"pluralCategories":["one","other"],"roundingIncrement":1,"roundingMode":"halfExpand","roundingPriority":"morePrecision","trailingZeroDisplay":"auto"}"#,
            ),
            (
                "JSON.stringify(new Intl.PluralRules('en',{notation:'compact',compactDisplay:'long'}).resolvedOptions())",
                r#"{"locale":"en","type":"cardinal","notation":"compact","compactDisplay":"long","minimumIntegerDigits":1,"minimumSignificantDigits":1,"maximumSignificantDigits":2,"pluralCategories":["one","other"],"roundingIncrement":1,"roundingMode":"halfExpand","roundingPriority":"morePrecision","trailingZeroDisplay":"auto"}"#,
            ),
            (
                "JSON.stringify(new Intl.PluralRules('en',{roundingIncrement:5}).resolvedOptions())",
                r#"{"locale":"en","type":"cardinal","notation":"standard","minimumIntegerDigits":1,"minimumFractionDigits":0,"maximumFractionDigits":3,"pluralCategories":["one","other"],"roundingIncrement":5,"roundingMode":"halfExpand","roundingPriority":"auto","trailingZeroDisplay":"auto"}"#,
            ),
        ];
        for (source, expected) in rows {
            assert_eq!(eval(source), *expected, "{source}");
        }
    }

    #[test]
    fn segmenter_offsets_and_boundaries_match_node() {
        let rows: &[(&str, &str)] = &[
            (
                r#"Array.from(new Intl.Segmenter('en').segment('😀abc'),function(s){return s.segment+':'+s.index}).join('|')"#,
                "😀:0|a:2|b:3|c:4",
            ),
            (
                r#"Array.from(new Intl.Segmenter('en').segment('éab'),function(s){return s.segment+':'+s.index}).join('|')"#,
                "é:0|a:1|b:2",
            ),
            (
                r#"Array.from(new Intl.Segmenter('en').segment('éa'),function(s){return s.segment+':'+s.index}).join('|')"#,
                "e\u{301}:0|a:2",
            ),
            (
                r#"Array.from(new Intl.Segmenter('en').segment('👨‍👩‍👧‍👦a'),function(s){return s.segment+':'+s.index}).join('|')"#,
                "👨‍👩‍👧‍👦:0|a:11",
            ),
            (
                r#"Array.from(new Intl.Segmenter('en').segment('🇺🇸a'),function(s){return s.segment+':'+s.index}).join('|')"#,
                "🇺🇸:0|a:4",
            ),
            (
                r#"Array.from(new Intl.Segmenter('en').segment('\r\na'),function(s){return s.segment+':'+s.index}).join('|')"#,
                "\r\n:0|a:2",
            ),
            (
                r#"Array.from(new Intl.Segmenter('en',{granularity:'word'}).segment('hello 😀 world'),function(s){return s.segment+':'+s.isWordLike+':'+s.index}).join('|')"#,
                "hello:true:0| :false:5|😀:false:6| :false:8|world:true:9",
            ),
            (
                r#"Array.from(new Intl.Segmenter('en',{granularity:'word'}).segment('hi there'),function(s){return s.segment+':'+s.isWordLike+':'+s.index}).join('|')"#,
                "hi:true:0| :false:2|there:true:3",
            ),
            (
                r#"Array.from(new Intl.Segmenter('en',{granularity:'sentence'}).segment('Hello 😀 world. Done! 😀'),function(s){return s.segment+':'+s.index}).join('|')"#,
                "Hello 😀 world. :0|Done! :16|😀:22",
            ),
            (
                r#"Array.from(new Intl.Segmenter('en',{granularity:'sentence'}).segment('Hi. 😀 Bye!'),function(s){return s.segment+':'+s.index}).join('|')"#,
                "Hi. :0|😀 Bye!:4",
            ),
            (
                r#"var s = new Intl.Segmenter('en').segment('😀abc'); var c = s.containing(1); c.segment + ':' + c.index"#,
                "😀:0",
            ),
            (
                r#"var s = new Intl.Segmenter('en').segment('😀abc'); var c = s.containing(2); c.segment + ':' + c.index"#,
                "a:2",
            ),
        ];
        for (source, expected) in rows {
            assert_eq!(eval(source), *expected, "{source}");
        }
    }
}
