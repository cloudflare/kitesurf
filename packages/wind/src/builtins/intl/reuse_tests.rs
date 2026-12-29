// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;
use alloc::string::String;

use super::formatter::take_reads;
use crate::eval_fresh;

fn eval(body: &str) -> String {
    let source = format!("(function(){{{body}}})()");
    eval_fresh(&source).unwrap_or_else(|error| panic!("{body}: {error}"))
}

fn check(rows: &[(&str, &str)]) {
    for (value, expected) in rows {
        assert_eq!(eval(&format!("return {value}")), *expected, "{value}");
    }
}

#[test]
fn formatters_work_out_their_state_once() {
    let bodies = [
        "var f=new Intl.NumberFormat('de-DE'),s;for(var i=0;i<50;i++){s=f.format(i);f.formatToParts(i)}return s",
        "var f=new Intl.PluralRules('ru-RU'),s;for(var i=0;i<50;i++)s=f.select(i);return s",
        "var f=new Intl.RelativeTimeFormat('pl-PL'),s;for(var i=0;i<50;i++){s=f.format(i,'day');f.formatToParts(i,'day')}return s",
        "var f=new Intl.ListFormat('es-ES'),s;for(var i=0;i<50;i++)s=f.format(['a','b']);return s",
        "var f=new Intl.DateTimeFormat('ar-EG'),s;for(var i=0;i<50;i++)s=f.format(i);return s",
        "var s;for(var i=0;i<50;i++)s=(i).toLocaleString('fr-FR')+new Intl.NumberFormat('fr-FR').format(i);return s",
        "var s;for(var i=0;i<50;i++)s=new Date(i).toLocaleDateString('en-GB');return s",
    ];
    let expected = [
        "49",
        "many",
        "za 49 dni",
        "a and b",
        "١/١/١٩٧٠",
        "4949",
        "1/1/1970",
    ];
    for (body, expected) in bodies.into_iter().zip(expected) {
        take_reads();
        assert_eq!(eval(body), expected, "{body}");
        let reads = take_reads();
        assert!(reads <= 2, "{reads} for {body}");
    }
}

#[test]
fn locale_strings_leave_format_functions_with_their_formatter() {
    let body = "\
        var at=function(self,o){\
            o.timeZone='UTC';return Intl.DateTimeFormat.call(self,'en-US',o)\
        };\
        var all=[at(undefined,{year:'numeric'}),at(undefined,{month:'long'}),\
            new Intl.NumberFormat('de')];\
        var formats=all.map(function(f){return f.format});\
        var log=[];\
        function round(){\
            log.push(new Date(0).toLocaleString('en-US',{timeZone:'UTC',weekday:'long'}));\
            log.push((1.5).toLocaleString('de'));\
            formats.forEach(function(format,i){\
                log.push(format(1234),format===all[i].format,formats.indexOf(format)===i)\
            });\
        }\
        round();\
        var legacy=at(Object.create(Intl.DateTimeFormat.prototype),{day:'numeric'});\
        all.push(legacy);formats.push(legacy.format);\
        round();\
        return log.join()";
    let shared = "Thursday,1,5,1970,true,true,January,true,true,1.234,true,true";
    assert_eq!(eval(body), format!("{shared},{shared},1,true,true"));
}

#[test]
fn formatters_in_turn_keep_their_own_options() {
    let body = "\
        var all=[];\
        for(var i=0;i<120;i++){\
            var o={minimumFractionDigits:i%20,minimumIntegerDigits:1+i%6};\
            all.push([new Intl.NumberFormat('en',o),(7).toFixed(i%20).padStart(i%20+1+i%6+(i%20?1:0),'0')]);\
        }\
        for(var round=0;round<2;round++)for(var pair of all){\
            var text=pair[0].format(7).replace(/,/g,'');\
            if(text!==pair[1])return text+' is not '+pair[1];\
        }\
        return 'same'";
    assert_eq!(eval(body), "same");
}

#[test]
fn numbers_use_the_signs_of_their_locale() {
    check(&[
        (
            "new Intl.NumberFormat('ar-u-nu-arab').format(-1234.5)",
            "-١٬٢٣٤٫٥",
        ),
        (
            "new Intl.NumberFormat('ar-u-nu-arab').resolvedOptions().locale",
            "ar-u-nu-arab",
        ),
        (
            "new Intl.NumberFormat('en-IN').format(1234567.891)",
            "12,34,567.891",
        ),
        ("new Intl.NumberFormat('en-IN').format(123456)", "1,23,456"),
        ("new Intl.NumberFormat('en').format(123456)", "123,456"),
        ("new Intl.NumberFormat('pl').format(1234)", "1234"),
        ("new Intl.NumberFormat('pl').format(12345)", "12\u{a0}345"),
        (
            "new Intl.NumberFormat('pt-PT').format(12345.6)",
            "12\u{a0}345,6",
        ),
        (
            "new Intl.NumberFormat('en',{minimumIntegerDigits:5}).format(12)",
            "00,012",
        ),
        ("new Intl.NumberFormat('en').format(-0)", "-0"),
        (
            "new Intl.NumberFormat('en').format(1e21)",
            "1,000,000,000,000,000,000,000",
        ),
        ("new Intl.NumberFormat('en').format(0.0005)", "0.001"),
        ("new Intl.NumberFormat('en').format(999.9996)", "1,000"),
        ("new Intl.NumberFormat('en').format('  -0x10')", "NaN"),
        ("new Intl.NumberFormat('en').format('0x10')", "16"),
        (
            "new Intl.NumberFormat('en').format('-12345678901234567890.5')",
            "-12,345,678,901,234,567,890.5",
        ),
        ("new Intl.NumberFormat('zh-TW').format(NaN)", "非數值"),
        (
            "new Intl.NumberFormat('en',{signDisplay:'always'}).format(Infinity)",
            "+∞",
        ),
    ]);
}

#[test]
fn styles_put_their_text_around_the_number() {
    let parts = "\
        var f=new Intl.NumberFormat('de',{style:'currency',currency:'EUR'});\
        return f.formatToParts(-1234.5).map(function(p){return p.type+'='+p.value}).join('|')";
    assert_eq!(
        eval(parts),
        "minusSign=-|integer=1|group=.|integer=234|decimal=,|fraction=50|literal=\u{a0}|currency=€"
    );
    check(&[
        (
            "new Intl.NumberFormat('en',{style:'currency',currency:'USD',currencySign:'accounting'}).format(-5)",
            "($5.00)",
        ),
        (
            "new Intl.NumberFormat('en',{style:'currency',currency:'NGN'}).format(5)",
            "NGN 5.00",
        ),
        (
            "new Intl.NumberFormat('ko',{style:'currency',currency:'USD'}).format(5)",
            "US$5.00",
        ),
        (
            "new Intl.NumberFormat('ja',{style:'unit',unit:'kilometer-per-hour',unitDisplay:'long'}).format(-3)",
            "時速 -3 キロメートル",
        ),
        (
            "[1,2].map(new Intl.NumberFormat('en',{style:'unit',unit:'day'}).format).join()",
            "1 day,2 days",
        ),
        (
            "new Intl.NumberFormat('en',{notation:'scientific'}).format(12345)",
            "1.235E4",
        ),
        (
            "new Intl.NumberFormat('en',{notation:'engineering'}).format(0.00012)",
            "120E-6",
        ),
        (
            "new Intl.NumberFormat('en-IN',{notation:'compact'}).format(250000)",
            "2.5L",
        ),
        (
            "new Intl.NumberFormat('zh-TW',{notation:'compact'}).format(12345)",
            "1.2萬",
        ),
        (
            "new Intl.NumberFormat('zh-CN',{notation:'compact'}).format(1234)",
            "1234",
        ),
        (
            "new Intl.NumberFormat('ko',{notation:'compact'}).format(1234)",
            "1.2천",
        ),
        (
            "new Intl.NumberFormat('en',{notation:'compact',compactDisplay:'long'}).format(1e9)",
            "1 billion",
        ),
    ]);
}

#[test]
fn precision_follows_the_rounding_priority() {
    let body = "\
        return ['auto','morePrecision','lessPrecision'].map(function(p){\
            var o={maximumSignificantDigits:2,maximumFractionDigits:1,roundingPriority:p};\
            return new Intl.NumberFormat('en',o).format(123.456);\
        }).join()";
    assert_eq!(eval(body), "120,123.5,120");
    check(&[
        (
            "new Intl.NumberFormat('en',{minimumSignificantDigits:4}).format(12)",
            "12.00",
        ),
        (
            "new Intl.NumberFormat('en',{minimumFractionDigits:2,trailingZeroDisplay:'stripIfInteger'}).format(12)",
            "12",
        ),
        (
            "new Intl.NumberFormat('en',{roundingIncrement:50,maximumFractionDigits:2,minimumFractionDigits:2}).format(1.3)",
            "1.50",
        ),
    ]);
}

#[test]
fn ranges_write_common_parts_once() {
    let euro =
        "new Intl.NumberFormat('de',{style:'currency',currency:'EUR',maximumFractionDigits:0})";
    let dollar = "new Intl.NumberFormat('en',{style:'currency',currency:'USD',maximumFractionDigits:0,signDisplay:'always'})";
    check(&[
        (&format!("{euro}.formatRange(3,5)"), "3 – 5\u{a0}€"),
        (&format!("{euro}.formatRange(5,3)"), "3 – 5\u{a0}€"),
        (&format!("{euro}.formatRange(3,3)"), "~3\u{a0}€"),
        (&format!("{dollar}.formatRange(3,5)"), "+$3–5"),
        (
            &format!("{euro}.formatRangeToParts(3,5).map(p=>p.source[0]+p.value).join('|')"),
            "s3|s – |e5|s\u{a0}|s€",
        ),
        (
            "new Intl.NumberFormat('en',{signDisplay:'always'}).formatRange(3,5)",
            "+3–5",
        ),
    ]);
}

#[test]
fn plural_rules_see_the_written_number() {
    check(&[
        (
            "[0,1,2,3,11,100,1.5,-1,NaN,Infinity].map(n=>new Intl.PluralRules('ar').select(n)).join()",
            "zero,one,two,few,many,other,other,one,other,other",
        ),
        ("new Intl.PluralRules('fr').select(1e21)", "many"),
        (
            "new Intl.PluralRules('en',{minimumFractionDigits:1}).select(1)",
            "other",
        ),
        (
            "new Intl.PluralRules('en',{minimumIntegerDigits:3,maximumFractionDigits:0}).select(0.6)",
            "one",
        ),
        (
            "new Intl.PluralRules('cy',{type:'ordinal'}).resolvedOptions().pluralCategories.join()",
            "zero,one,two,few,many,other",
        ),
    ]);
}

#[test]
fn relative_times_tag_the_parts_of_the_number() {
    check(&[
        (
            "new Intl.RelativeTimeFormat('en').format(1234.5678,'days')",
            "in 1,234.568 days",
        ),
        (
            "new Intl.RelativeTimeFormat('ar-u-nu-arab').format(-2,'hour')",
            "٢ hours ago",
        ),
        (
            "new Intl.RelativeTimeFormat('pl').format(-5,'month')",
            "5 miesięcy temu",
        ),
        (
            "new Intl.RelativeTimeFormat('en',{numeric:'auto'}).format(-0,'day')",
            "today",
        ),
        (
            "new Intl.RelativeTimeFormat('en',{numeric:'auto'}).format(1,'hour')",
            "in 1 hour",
        ),
        (
            "new Intl.RelativeTimeFormat('en').formatToParts(-1.5,'day').map(p=>p.type+':'+p.value+':'+p.unit).join('|')",
            "integer:1:day|decimal:.:day|fraction:5:day|literal: days ago:undefined",
        ),
        (
            "JSON.stringify(new Intl.RelativeTimeFormat('en').formatToParts(1,'day')[1])",
            r#"{"type":"integer","value":"1","unit":"day"}"#,
        ),
    ]);
}

#[test]
fn dates_use_the_digits_of_their_locale() {
    check(&[
        (
            "new Intl.DateTimeFormat('ar',{timeZone:'UTC',dateStyle:'short'}).format(0)",
            "١/١/٧٠",
        ),
        (
            "new Intl.DateTimeFormat('en',{timeZone:'+05:30',timeStyle:'short'}).format(0)",
            "5:30 AM",
        ),
        (
            "new Intl.DateTimeFormat('en',{timeZone:'UTC',second:'numeric',fractionalSecondDigits:2}).format(5078)",
            "5",
        ),
        (
            "new Intl.DateTimeFormat('en',{timeZone:'UTC',dateStyle:'medium',timeStyle:'long'}).format(0)",
            "Jan 1, 1970, 12:00:00 AM UTC",
        ),
        (
            "new Intl.DateTimeFormat('en',{timeZone:'UTC',month:'short',year:'numeric',day:'numeric'}).formatRangeToParts(0,864e5*40).map(p=>p.source[0]+p.value).join('|')",
            "sJan|s |s1|s – |eFeb|e |e10|s, |s1970",
        ),
    ]);
}

const LOGGER: &str = "\
    var log=[];\
    var options=new Proxy({},{get:function(t,k){log.push(k);return undefined}});";
const NUMBER_OPTIONS: &str = "localeMatcher,numberingSystem,style,currency,currencyDisplay,\
    currencySign,unit,unitDisplay,notation,minimumIntegerDigits,minimumFractionDigits,\
    maximumFractionDigits,minimumSignificantDigits,maximumSignificantDigits,roundingIncrement,\
    roundingMode,roundingPriority,trailingZeroDisplay,compactDisplay,useGrouping,signDisplay";

#[test]
fn options_are_read_once_and_in_order() {
    for use_options in [
        "var f=new Intl.NumberFormat('en',options);f.format(1);f.format(2)",
        "(1).toLocaleString('en',options)",
    ] {
        let body = format!("{LOGGER}{use_options};return log.join()");
        assert_eq!(eval(&body), NUMBER_OPTIONS, "{use_options}");
    }
    let invalid = format!(
        "{LOGGER}for(var i=0;i<2;i++)try{{new Intl.PluralRules('en-',options)}}catch(e){{log.push(e.name)}}return log.join()"
    );
    assert_eq!(eval(&invalid), "RangeError,RangeError");
}

#[test]
fn locales_are_remembered_by_their_exact_text() {
    check(&[
        (
            "['en-us','EN-us','en-US','iw','he','sr-YU','en-u-nu-latn-x-a'].map(t=>Intl.getCanonicalLocales(t)[0]).join()",
            "en-US,en-US,en-US,he,he,sr-RS,en-u-nu-latn-x-a",
        ),
        (
            "Intl.PluralRules.supportedLocalesOf(['de-de','zxx','de-DE','en-a-bcd']).join()",
            "de-DE,en-a-bcd",
        ),
        (
            "Intl.getCanonicalLocales('en-x-'+'abcdefgh-'.repeat(80)+'end')[0].length",
            "728",
        ),
    ]);
}

#[test]
fn locale_strings_respect_a_replaced_getter() {
    for (kind, value, builtin) in [
        ("NumberFormat", "(1234)", "1.234"),
        ("NumberFormat", "(1234n)", "1.234"),
        ("DateTimeFormat", "new Date(0)", "1.1.1970, 00:00:00"),
    ] {
        let replaced = format!(
            "Object.defineProperty(Intl.{kind}.prototype,'format',{{get:function(){{return function(v){{return 'page '+typeof v}}}}}});return {value}.toLocaleString('de')"
        );
        let given = if value.ends_with("n)") {
            "bigint"
        } else {
            "number"
        };
        assert_eq!(eval(&replaced), format!("page {given}"), "{value}");
        let legacy = format!(
            "Intl.{kind}.call(Object.create(Intl.{kind}.prototype));return {value}.toLocaleString('de')"
        );
        assert_eq!(eval(&legacy), builtin, "{value}");
        assert_eq!(
            eval(&format!("return {value}.toLocaleString('de')")),
            builtin
        );
    }
}

#[test]
fn receivers_are_checked_before_anything_else() {
    let body = "\
        var log=[],number={valueOf:function(){log.push('valueOf');return 1}};\
        var methods=[Intl.PluralRules.prototype.select,Intl.RelativeTimeFormat.prototype.format,\
            Intl.NumberFormat.prototype.formatToParts,Intl.ListFormat.prototype.format];\
        [{},undefined,new Intl.Collator('en'),Intl.PluralRules.prototype].forEach(function(self){\
            methods.forEach(function(method){\
                try{method.call(self,number,'day');log.push('none')}catch(e){log.push(e.name)}\
            })\
        });\
        return log.filter(function(name){return name!=='TypeError'}).length+' '+log.length";
    assert_eq!(eval(body), "0 16");
    check(&[
        ("Object.freeze(new Intl.PluralRules('en')).select(1)", "one"),
        (
            "Object.freeze(new Intl.NumberFormat('en')).format(1234)",
            "1,234",
        ),
        (
            "new (class extends Intl.NumberFormat{})('de').format(1234.5)",
            "1.234,5",
        ),
    ]);
}

#[test]
fn lists_are_read_as_the_page_defines() {
    check(&[
        (
            "new Intl.ListFormat('en').format(['a','b','c'])",
            "a, b, and c",
        ),
        ("new Intl.ListFormat('en').format([])", ""),
        ("new Intl.ListFormat('en').format('ab')", "a and b"),
        (
            "new Intl.ListFormat('en').format(new Set(['ä','漢']))",
            "ä and 漢",
        ),
        (
            "new Intl.ListFormat('es',{type:'unit'}).format(['a','b','c'])",
            "a, b y c",
        ),
    ]);
    let own = "\
        var list=['a','b'];\
        list[Symbol.iterator]=function*(){yield 'x';yield 'y'};\
        return new Intl.ListFormat('en').format(list)";
    assert_eq!(eval(own), "x and y");
    let shared = "\
        Array.prototype[Symbol.iterator]=function*(){yield this.length+''};\
        return new Intl.ListFormat('en').format(['a','b'])";
    assert_eq!(eval(shared), "2");
    let element = "\
        var log=[],list=['a','b'];\
        Object.defineProperty(list,1,{get:function(){log.push('get');return 'c'}});\
        log.push(new Intl.ListFormat('en').format(list));\
        try{new Intl.ListFormat('en').format(['a',,'c'])}catch(e){log.push(e.name)}\
        try{new Intl.ListFormat('en').format(['a',1])}catch(e){log.push(e.name)}\
        return log.join()";
    assert_eq!(eval(element), "get,a and c,TypeError,TypeError");
}

#[test]
fn durations_combine_units_of_different_styles() {
    check(&[
        (
            "new Intl.DurationFormat('en',{style:'digital'}).format({hours:1,minutes:2,seconds:3,milliseconds:450})",
            "1:02:03.45",
        ),
        (
            "new Intl.DurationFormat('en',{style:'long'}).format({days:1,hours:-0})",
            "1 day",
        ),
        (
            "new Intl.DurationFormat('en',{style:'long'}).formatToParts({hours:1,minutes:2}).map(p=>p.value+'/'+p.unit).join('|')",
            "1/hour| /hour|hour/hour|, /undefined|2/minute| /minute|minutes/minute",
        ),
    ]);
}
