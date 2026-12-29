// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Intl.NumberFormat`, `format`, `formatToParts`, and `formatRange`.

pub(in crate::builtins::intl) mod decimal;
mod duration;
mod format;
#[cfg(test)]
mod bound_function_tests;
#[cfg(test)]
mod percent_style_tests;

use super::formatter::{self, choice, state_fields, word};
use super::{
    BRAND_NUMBER_FORMAT, Host, Receiver, ResolvedOptions, add_method, alloc_intl_instance,
    canonicalize_locale_list, default_proto, finish_instance, get_option_number, get_option_string,
    get_prop, install_intl_class, join_fields, make_bound_function, numbering_system_name,
    option_get, options_object, requested_parts, resolved_numbering_locale, split_fields, tables,
    to_bool, to_text, type_value_option, with_receiver,
};
use crate::builtins::{R, arg, err, with_roots};
use crate::error::ErrorKind;
use crate::value::Value;
use crate::vm::Vm;
pub(super) use duration::install_duration_format;

const DIGITS: &str = "adlm=𞥐𞥑𞥒𞥓𞥔𞥕𞥖𞥗𞥘𞥙 ahom=𑜰𑜱𑜲𑜳𑜴𑜵𑜶𑜷𑜸𑜹 arab=٠١٢٣٤٥٦٧٨٩ arabext=۰۱۲۳۴۵۶۷۸۹ bali=᭐᭑᭒᭓᭔᭕᭖᭗᭘᭙ beng=০১২৩৪৫৬৭৮৯ deva=०१२३४५६७८९ fullwide=０１２３４５６７８９ gujr=૦૧૨૩૪૫૬૭૮૯ guru=੦੧੨੩੪੫੬੭੮੯ hanidec=〇一二三四五六七八九 khmr=០១២៣៤៥៦៧៨៩ knda=೦೧೨೩೪೫೬೭೮೯ laoo=໐໑໒໓໔໕໖໗໘໙ latn=0123456789 mlym=൦൧൨൩൪൫൬൭൮൯ mymr=၀၁၂၃၄၅၆၇၈၉ orya=୦୧୨୩୪୫୬୭୮୯ tamldec=௦௧௨௩௪௫௬௭௮௯ telu=౦౧౨౩౪౫౬౭౮౯ thai=๐๑๒๓๔๕๖๗๘๙ tibt=༠༡༢༣༤༥༦༧༨༩ bhks=𑱐𑱑𑱒𑱓𑱔𑱕𑱖𑱗𑱘𑱙 brah=𑁦𑁧𑁨𑁩𑁪𑁫𑁬𑁭𑁮𑁯 cakm=𑄶𑄷𑄸𑄹𑄺𑄻𑄼𑄽𑄾𑄿 cham=꩐꩑꩒꩓꩔꩕꩖꩗꩘꩙ diak=𑥐𑥑𑥒𑥓𑥔𑥕𑥖𑥗𑥘𑥙 gara=𐵀𐵁𐵂𐵃𐵄𐵅𐵆𐵇𐵈𐵉 gong=𑶠𑶡𑶢𑶣𑶤𑶥𑶦𑶧𑶨𑶩 gonm=𑵐𑵑𑵒𑵓𑵔𑵕𑵖𑵗𑵘𑵙 gukh=𖄰𖄱𖄲𖄳𖄴𖄵𖄶𖄷𖄸𖄹 hmng=𖭐𖭑𖭒𖭓𖭔𖭕𖭖𖭗𖭘𖭙 hmnp=𞅀𞅁𞅂𞅃𞅄𞅅𞅆𞅇𞅈𞅉 java=꧐꧑꧒꧓꧔꧕꧖꧗꧘꧙ kali=꤀꤁꤂꤃꤄꤅꤆꤇꤈꤉ kawi=𑽐𑽑𑽒𑽓𑽔𑽕𑽖𑽗𑽘𑽙 krai=𖵰𖵱𖵲𖵳𖵴𖵵𖵶𖵷𖵸𖵹 lana=᪀᪁᪂᪃᪄᪅᪆᪇᪈᪉ lanatham=᪐᪑᪒᪓᪔᪕᪖᪗᪘᪙ lepc=᱀᱁᱂᱃᱄᱅᱆᱇᱈᱉ limb=᥆᥇᥈᥉᥊᥋᥌᥍᥎᥏ mathbold=𝟎𝟏𝟐𝟑𝟒𝟓𝟔𝟕𝟖𝟗 mathdbl=𝟘𝟙𝟚𝟛𝟜𝟝𝟞𝟟𝟠𝟡 mathmono=𝟶𝟷𝟸𝟹𝟺𝟻𝟼𝟽𝟾𝟿 mathsanb=𝟬𝟭𝟮𝟯𝟰𝟱𝟲𝟳𝟴𝟵 mathsans=𝟢𝟣𝟤𝟥𝟦𝟧𝟨𝟩𝟪𝟫 modi=𑙐𑙑𑙒𑙓𑙔𑙕𑙖𑙗𑙘𑙙 mong=᠐᠑᠒᠓᠔᠕᠖᠗᠘᠙ mroo=𖩠𖩡𖩢𖩣𖩤𖩥𖩦𖩧𖩨𖩩 mtei=꯰꯱꯲꯳꯴꯵꯶꯷꯸꯹ mymrepka=𑛚𑛛𑛜𑛝𑛞𑛟𑛠𑛡𑛢𑛣 mymrpao=𑛐𑛑𑛒𑛓𑛔𑛕𑛖𑛗𑛘𑛙 mymrshan=႐႑႒႓႔႕႖႗႘႙ mymrtlng=꧰꧱꧲꧳꧴꧵꧶꧷꧸꧹ nagm=𞓰𞓱𞓲𞓳𞓴𞓵𞓶𞓷𞓸𞓹 newa=𑑐𑑑𑑒𑑓𑑔𑑕𑑖𑑗𑑘𑑙 nkoo=߀߁߂߃߄߅߆߇߈߉ olck=᱐᱑᱒᱓᱔᱕᱖᱗᱘᱙ onao=𞗱𞗲𞗳𞗴𞗵𞗶𞗷𞗸𞗹𞗺 osma=𐒠𐒡𐒢𐒣𐒤𐒥𐒦𐒧𐒨𐒩 outlined=𜳰𜳱𜳲𜳳𜳴𜳵𜳶𜳷𜳸𜳹 rohg=𐴰𐴱𐴲𐴳𐴴𐴵𐴶𐴷𐴸𐴹 saur=꣐꣑꣒꣓꣔꣕꣖꣗꣘꣙ segment=🯰🯱🯲🯳🯴🯵🯶🯷🯸🯹 shrd=𑇐𑇑𑇒𑇓𑇔𑇕𑇖𑇗𑇘𑇙 sind=𑋰𑋱𑋲𑋳𑋴𑋵𑋶𑋷𑋸𑋹 sinh=෦෧෨෩෪෫෬෭෮෯ sora=𑃰𑃱𑃲𑃳𑃴𑃵𑃶𑃷𑃸𑃹 sund=᮰᮱᮲᮳᮴᮵᮶᮷᮸᮹ sunu=𑯰𑯱𑯲𑯳𑯴𑯵𑯶𑯷𑯸𑯹 takr=𑛀𑛁𑛂𑛃𑛄𑛅𑛆𑛇𑛈𑛉 talu=᧐᧑᧒᧓᧔᧕᧖᧗᧘᧙ tirh=𑓐𑓑𑓒𑓓𑓔𑓕𑓖𑓗𑓘𑓙 tnsa=𖫀𖫁𖫂𖫃𖫄𖫅𖫆𖫇𖫈𖫉 tols=𑷠𑷡𑷢𑷣𑷤𑷥𑷦𑷧𑷨𑷩 vaii=꘠꘡꘢꘣꘤꘥꘦꘧꘨꘩ wara=𑣠𑣡𑣢𑣣𑣤𑣥𑣦𑣧𑣨𑣩 wcho=𞋰𞋱𞋲𞋳𞋴𞋵𞋶𞋷𞋸𞋹";

struct Config {
    locale: String,
    numbering_system: String,
    currency: String,
    unit: String,
}

impl Config {
    }
}
state_fields!(Config {
    locale: String = locale, numbering_system: String = numbering_system,
    style: &'static str = style, currency: String = currency,
    currency_display: &'static str = currency_display,
    currency_sign: &'static str = currency_sign, unit: String = unit,
    unit_display: &'static str = unit_display, use_grouping: &'static str = use_grouping,
    notation: &'static str = notation, compact_display: &'static str = compact_display,
    sign_display: &'static str = sign_display, mode: &'static str = limits.mode,
    priority: &'static str = limits.priority,
    trailing_zero: &'static str = limits.trailing_zero,
    min_int: u32 = limits.min_int, min_frac: u32 = limits.min_frac,
    max_frac: u32 = limits.max_frac, min_sig: u32 = limits.min_sig,
    max_sig: u32 = limits.max_sig, increment: u32 = limits.increment
} build Self {
    locale, numbering_system, style, currency, currency_display, currency_sign, unit,
    unit_display, use_grouping, notation, compact_display, sign_display,
    limits: Limits {
        min_int, min_frac, max_frac, min_sig, max_sig, increment, mode, priority, trailing_zero
    }
});

fn well_formed_currency(value: &str) -> bool {
    value.len() == 3 && value.bytes().all(|b| b.is_ascii_alphabetic())
}
fn well_formed_unit(value: &str) -> bool {
    }
}
fn currency_digits(code: &str) -> u32 {
    match code {
        "BIF" | "CLP" | "DJF" | "GNF" | "ISK" | "JPY" | "KMF" | "KRW" | "PYG" | "RWF" | "UGX"
        | "VND" | "VUV" | "XAF" | "XOF" | "XPF" => 0,
        "BHD" | "IQD" | "JOD" | "KWD" | "LYD" | "OMR" | "TND" => 3,
        "CLF" | "UYW" => 4,
        _ => 2,
    }
}

fn number_format_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    with_receiver(
        vm,
        host,
        this,
        number_format_ctor,
        "NumberFormat",
        true,
        |vm, host, receiver| number_format_init(vm, host, receiver, args),
    )
}

fn number_format_init(vm: &mut Vm, host: Host<'_>, receiver: Receiver, args: &[Value]) -> R<Value> {
    formatter::locale_matcher(vm, host, options)?;
    let numbering_option = type_value_option(vm, host, options, "numberingSystem")?;
    let parsed = requested_parts(&locales);
    let (numbering_system, _) = numbering_system_name(parsed.keyword("nu"), numbering_option);
    let currency_option = get_option_string(vm, host, options, "currency")?;
    let currency = match currency_option {
        Some(code) => {
            if !well_formed_currency(&code) {
                return Err(err(ErrorKind::RangeError, "invalid currency code"));
            }
            code.to_ascii_uppercase()
        }
        None => String::new(),
    };
    if style == "currency" && currency.is_empty() {
        return Err(err(ErrorKind::TypeError, "currency is required"));
    }
    let unit_option = get_option_string(vm, host, options, "unit")?;
    let unit = match unit_option {
        Some(unit) => {
            if !well_formed_unit(&unit) {
                return Err(err(ErrorKind::RangeError, "invalid unit"));
            }
            unit
        }
        None => String::new(),
    };
    if style == "unit" && unit.is_empty() {
        return Err(err(ErrorKind::TypeError, "unit is required"));
    }
    let min_int = get_option_number(vm, host, options, "minimumIntegerDigits", 1.0, 21.0)?
        .map_or(1, |value| value as u32);
    let min_frac_opt = get_option_number(vm, host, options, "minimumFractionDigits", 0.0, 100.0)?;
    let max_frac_opt = get_option_number(vm, host, options, "maximumFractionDigits", 0.0, 100.0)?;
    let min_sig_opt = get_option_number(vm, host, options, "minimumSignificantDigits", 1.0, 21.0)?;
    let max_sig_opt = get_option_number(vm, host, options, "maximumSignificantDigits", 1.0, 21.0)?;
    const INCREMENTS: &[u32] = &[
        1, 2, 5, 10, 20, 25, 50, 100, 200, 250, 500, 1000, 2000, 2500, 5000,
    ];
        return Err(err(ErrorKind::RangeError, "invalid roundingIncrement"));
    }
            return Err(err(
                ErrorKind::TypeError,
                "roundingIncrement requires auto roundingPriority",
            ));
        }
        if min_sig_opt.is_some() || max_sig_opt.is_some() {
            return Err(err(
                ErrorKind::TypeError,
                "roundingIncrement cannot be combined with significant digits",
            ));
        }
    }
    };
    let use_grouping_value = option_get(vm, host, options, "useGrouping")?;
    let use_grouping = if use_grouping_value.is_undefined() {
    } else if use_grouping_value.is_bool() {
        if to_bool(vm, use_grouping_value) {
            "always"
        } else {
            "false"
        }
    } else {
        let text = to_text(vm, host, use_grouping_value)?;
        }
    };
        ("currency", "standard") => {
            let digits = currency_digits(&currency);
            (digits, digits)
        }
        ("percent", _) | ("currency", "compact") => (0, 0),
        _ => (0, 3),
    };
    let significant = min_sig_opt.is_some() || max_sig_opt.is_some();
    let (min_frac, max_frac, min_sig, max_sig) = if significant {
        let min_sig = min_sig_opt.unwrap_or(1.0) as u32;
        let max_sig = max_sig_opt.unwrap_or(21.0) as u32;
        if max_sig < min_sig {
            return Err(err(ErrorKind::RangeError, "invalid significant digits"));
        }
        let min_frac = min_frac_opt.unwrap_or(default_min_frac as f64) as u32;
        let max_frac = max_frac_opt.unwrap_or(default_max_frac as f64) as u32;
        if max_frac < min_frac {
            return Err(err(ErrorKind::RangeError, "invalid fraction digits"));
        }
            (0, 0, min_sig, max_sig)
        } else {
            (min_frac, max_frac, min_sig, max_sig)
        }
    } else {
        let mut min_frac = min_frac_opt.unwrap_or(default_min_frac as f64) as u32;
        let mut max_frac = max_frac_opt.unwrap_or(default_max_frac as f64) as u32;
        if min_frac_opt.is_none() {
            min_frac = min_frac.min(max_frac);
        }
        if max_frac_opt.is_none() {
            max_frac = max_frac.max(min_frac);
        }
        if max_frac < min_frac {
            return Err(err(ErrorKind::RangeError, "invalid fraction digits"));
        }
            return Err(err(
                ErrorKind::RangeError,
                "roundingIncrement requires equal fraction digits",
            ));
        }
        (min_frac, max_frac, 0, 0)
    };
        locale: resolved_numbering_locale(&parsed, &numbering_system),
        numbering_system,
        style,
        currency,
        unit,
        use_grouping,
        notation,
}

fn format_getter(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    make_bound_function(vm, id, number_format_format_call, 1)
}
fn number_format_format_call(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
}
pub(crate) fn to_locale_string(
}

// Prototype and static methods.

fn resolved_options(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    with_roots(vm, |vm| {
        let out = ResolvedOptions::new(vm);
        out.text(vm, "locale", &config.locale)?;
        out.text(vm, "numberingSystem", &config.numbering_system)?;
        out.text(vm, "style", config.style)?;
        if config.style == "currency" {
            out.text(vm, "currency", &config.currency)?;
            out.text(vm, "currencyDisplay", config.currency_display)?;
            out.text(vm, "currencySign", config.currency_sign)?;
        }
        if config.style == "unit" {
            out.text(vm, "unit", &config.unit)?;
            out.text(vm, "unitDisplay", config.unit_display)?;
        }
        out.number(vm, "minimumIntegerDigits", limits.min_int)?;
            out.number(vm, "minimumFractionDigits", limits.min_frac)?;
            out.number(vm, "maximumFractionDigits", limits.max_frac)?;
        }
            out.number(vm, "minimumSignificantDigits", limits.min_sig)?;
            out.number(vm, "maximumSignificantDigits", limits.max_sig)?;
        }
        if config.use_grouping == "false" {
            out.boolean(vm, "useGrouping", false)?;
        } else {
            out.text(vm, "useGrouping", config.use_grouping)?;
        }
        out.text(vm, "notation", config.notation)?;
        if config.notation == "compact" {
            out.text(vm, "compactDisplay", config.compact_display)?;
        }
        out.text(vm, "signDisplay", config.sign_display)?;
        out.number(vm, "roundingIncrement", limits.increment)?;
        out.text(vm, "roundingMode", limits.mode)?;
        out.text(vm, "roundingPriority", limits.priority)?;
        out.text(vm, "trailingZeroDisplay", limits.trailing_zero)?;
        Ok(out.finish())
    })
}
fn format_to_parts(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
}
    }
}
    let start_value = arg(args, 0);
    let end_value = arg(args, 1);
    if start_value.is_undefined() || end_value.is_undefined() {
    }
    let start = parse_math_value(vm, host, start_value)?;
    let end = parse_math_value(vm, host, end_value)?;
    if matches!(start.special, Some(Special::Nan)) || matches!(end.special, Some(Special::Nan)) {
    } else {
        }
    };
    }
        "–"
    } else {
    };
}
}
fn format_range_to_parts(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
}
#[inline(never)]
pub(super) fn install(vm: &mut Vm, intl: Value) {
    install_intl_class(vm, intl, "NumberFormat", number_format_ctor, 0, |vm, pv| {
        add_method(vm, pv, "resolvedOptions", resolved_options, 0);
        add_method(vm, pv, "formatToParts", format_to_parts, 1);
        add_method(vm, pv, "formatRange", format_range, 2);
        add_method(vm, pv, "formatRangeToParts", format_range_to_parts, 2);
        crate::builtins::object::add_accessor(vm, pv, "format", Some(format_getter), None);
    });
}

#[cfg(test)]
mod tests {
    use crate::eval_fresh;
    fn eval(source: &str) -> String {
        eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
    }
    #[test]
    fn number_format_basics() {
        assert_eq!(
            eval("new Intl.NumberFormat('en-US').format(1234567.89)"),
            "1,234,567.89"
        );
        assert_eq!(
            eval("new Intl.NumberFormat('en-US',{useGrouping:false}).format(1000)"),
            "1000"
        );
        assert_eq!(
            eval("new Intl.NumberFormat('de-DE').format(1234.5)"),
            "1.234,5"
        );
        assert_eq!(
            eval("new Intl.NumberFormat('en-US',{style:'percent'}).format(0.25)"),
            "25%"
        );
        assert_eq!(
            eval("new Intl.NumberFormat('en-US',{style:'currency',currency:'USD'}).format(12.5)"),
            "$12.50"
        );
        assert_eq!(
            eval(
                "new Intl.NumberFormat('en-US',{style:'unit',unit:'kilometer-per-hour'}).format(5)"
            ),
            "5 km/h"
        );
        assert_eq!(
            eval("new Intl.NumberFormat('en-US',{minimumFractionDigits:2}).format(1.5)"),
            "1.50"
        );
        assert_eq!(
            eval(
                "new Intl.NumberFormat('en-US',{minimumSignificantDigits:3,maximumSignificantDigits:5}).format(1.5)"
            ),
            "1.50"
        );
        assert_eq!(
            eval("new Intl.NumberFormat('en-US',{notation:'compact'}).format(9876)"),
            "9.9K"
        );
        assert_eq!(
            eval("new Intl.NumberFormat('en-US').resolvedOptions().style"),
            "decimal"
        );
        assert_eq!(
            eval("new Intl.NumberFormat('en-US').resolvedOptions().minimumFractionDigits"),
            "0"
        );
        assert_eq!(
            eval("new Intl.NumberFormat('en-US').resolvedOptions().maximumFractionDigits"),
            "3"
        );
        assert_eq!(
            eval("Intl.NumberFormat.supportedLocalesOf(['en-US','zxx']).join(',')"),
            "en-US"
        );
        assert_eq!(
            eval(
                "(function(){ try { new Intl.NumberFormat('en',{currency:'US'}); return 'no'; } catch(e) { return e.name; } })()"
            ),
            "RangeError"
        );
        assert_eq!(
            eval(
                "new Intl.NumberFormat('en-US',{maximumFractionDigits:20}).format('987654321987654321')"
            ),
            "987,654,321,987,654,321"
        );
        assert_eq!(
            eval(
                "new Intl.NumberFormat('en-US',{roundingIncrement:2,minimumFractionDigits:1,maximumFractionDigits:1}).format(1.25)"
            ),
            "1.2"
        );
        assert_eq!(
            eval(
                "new Intl.NumberFormat('en-US',{roundingMode:'ceil',maximumSignificantDigits:2}).format(-1.15)"
            ),
            "-1.1"
        );
    }
    #[test]
    fn extreme_decimal_exponents_format_without_building_digits() {
        let rows: &[(&str, &str)] = &[
            (
                "new Intl.NumberFormat('en').format('1e1000000000')",
                "\u{221e}",
            ),
            (
                "new Intl.NumberFormat('en').format('1e2147483647')",
                "\u{221e}",
            ),
            (
                "new Intl.NumberFormat('en').format('1e2147483648')",
                "\u{221e}",
            ),
            (
                "(function(){try{new Intl.NumberFormat('en').format('1e-1000000000');return 'no error'}catch(e){return e.name+': '+e.message}})()",
                "TypeError: Internal error. Icu error.",
            ),
            ("new Intl.NumberFormat('en').format('1e-324')", "0"),
            ("new Intl.NumberFormat('en').format('1e-999999999')", "0"),
            ("new Intl.NumberFormat('en').format('1e309')", "\u{221e}"),
            ("new Intl.NumberFormat('en').format('1e308').length", "411"),
            (
                "new Intl.NumberFormat('en',{notation:'scientific'}).format('1e310')",
                "\u{221e}",
            ),
            (
                "new Intl.NumberFormat('en',{notation:'scientific'}).format('1e308')",
                "1E308",
            ),
            (
                "new Intl.NumberFormat('en',{notation:'scientific'}).format('1e-400')",
                "1E-400",
            ),
            (
                "new Intl.NumberFormat('en',{notation:'scientific'}).format(10n**400n)",
                "1E400",
            ),
            (
                "new Intl.NumberFormat('en',{notation:'scientific'}).format(10n**30n)",
                "1E30",
            ),
            (
                "new Intl.NumberFormat('en',{notation:'engineering'}).format(10n**400n)",
                "10E399",
            ),
            (
                "new Intl.NumberFormat('en',{notation:'compact'}).format(10n**30n)",
                "1,000,000,000,000,000,000T",
            ),
            (
                "new Intl.NumberFormat('en').format(10n**400n).length",
                "534",
            ),
            ("new Intl.NumberFormat('en').format(9876)", "9,876"),
        ];
        for (source, expected) in rows {
            assert_eq!(eval(source), *expected, "{source}");
        }
    }
    #[test]
    fn icu_decimal_exponent_limits_match_v8() {
        let caught = |source: &str| {
            let script = format!(
                "(function(){{try{{{source};return 'no error'}}catch(e){{return e.name+': '+e.message}}}})()"
            );
            eval(&script)
        };
        let rows: &[(&str, &str)] = &[
            ("new Intl.NumberFormat('en').format('1e-400')", "0"),
            (
                "new Intl.NumberFormat('en',{notation:'scientific'}).format('1e-400')",
                "1E-400",
            ),
            ("new Intl.NumberFormat('en').format('1e-10000')", "0"),
            (
                "new Intl.NumberFormat('en',{notation:'scientific'}).format('1e-10000')",
                "1E-10000",
            ),
            ("new Intl.NumberFormat('en').format('1e-1000000')", "0"),
            (
                "new Intl.NumberFormat('en',{notation:'scientific'}).format('1e-1000000')",
                "1E-1000000",
            ),
            ("new Intl.NumberFormat('en').format('1e-100000000')", "0"),
            (
                "new Intl.NumberFormat('en',{notation:'scientific'}).format('1e-100000000')",
                "1E-100000000",
            ),
            (
                "new Intl.NumberFormat('en',{notation:'scientific'}).format('1e-999999999')",
                "1E-999999999",
            ),
            ("new Intl.NumberFormat('en').format('1.5e-999999999')", "0"),
            (
                "new Intl.NumberFormat('en',{notation:'scientific'}).format('1.5e-999999999')",
                "1.5E-999999999",
            ),
            ("new Intl.NumberFormat('en').format('123e-1000000001')", "0"),
            (
                "new Intl.NumberFormat('en',{notation:'scientific'}).format('123e-1000000001')",
                "1.23E-999999999",
            ),
            (
                "new Intl.NumberFormat('en').format('1e1000000000')",
                "\u{221e}",
            ),
            (
                "new Intl.NumberFormat('en',{notation:'scientific'}).format('1e1000000000')",
                "\u{221e}",
            ),
            (
                "new Intl.NumberFormat('en').formatToParts('1e-100000000').length",
                "1",
            ),
            (
                "new Intl.NumberFormat('en').formatRange('1e-100000000', 1)",
                "0\u{2013}1",
            ),
            ("new Intl.NumberFormat('en').format('0.0e1000000000')", "0"),
            ("new Intl.NumberFormat('en').format('0e-1000000032')", "0"),
        ];
        for (source, expected) in rows {
            assert_eq!(eval(source), *expected, "{source}");
        }
        let errors = [
            "new Intl.NumberFormat('en').format('1e-1000000000')",
            "new Intl.NumberFormat('en',{notation:'scientific'}).format('1e-1000000000')",
            "new Intl.NumberFormat('en').format('1.5e-1000000000')",
            "new Intl.NumberFormat('en').format('123e-1000000002')",
            "new Intl.NumberFormat('en').format('0.1e-999999999')",
            "new Intl.NumberFormat('en').format('0e1000000000')",
            "new Intl.NumberFormat('en').format('0.0e1000000001')",
            "new Intl.NumberFormat('en').format('0e-1000000033')",
            "new Intl.NumberFormat('en',{maximumSignificantDigits:21}).format('1e-1000000000')",
            "new Intl.NumberFormat('en').formatToParts('1e-1000000000')",
            "new Intl.NumberFormat('en').formatRange('1e-1000000000', 1)",
        ];
        for source in errors {
            assert_eq!(
                caught(source),
                "TypeError: Internal error. Icu error.",
                "{source}"
            );
        }
    }
    #[test]
    fn locale_string_uses_intrinsic_constructors() {
        let rows: &[(&str, &str)] = &[
            (
                "(88776655n).toLocaleString('en-US',{maximumSignificantDigits:4})",
                "88,780,000",
            ),
            (
                "[(88776655n).toLocaleString(), (88776655n).toLocaleString('de-DE'), (0n).toLocaleString('en-US')].join('|')",
                "88,776,655|88.776.655|0",
            ),
            (
                "(12345n).toLocaleString() === new Intl.NumberFormat().format(12345n)",
                "true",
            ),
            (
                "(function(){var out=[];for(var pair of [[null],[[NaN]],['de_DE'],[undefined,{style:'invalid'}],[undefined,{style:'currency'}]]){try{(0n).toLocaleString.apply(0n,pair);out.push('none')}catch(e){out.push(e.name)}}return out.join(',')})()",
                "TypeError,TypeError,RangeError,RangeError,TypeError",
            ),
            (
                "(function(){var saved=Intl.NumberFormat;Object.defineProperty(Intl,'NumberFormat',{get:function(){throw new Error('tainted')},configurable:true});try{return [(1234.5).toLocaleString('en-US'),(1234n).toLocaleString('en-US')].join('|')}finally{Object.defineProperty(Intl,'NumberFormat',{value:saved,writable:true,enumerable:false,configurable:true})}})()",
                "1,234.5|1,234",
            ),
            (
                "(function(){var saved=Intl.DateTimeFormat;Object.defineProperty(Intl,'DateTimeFormat',{get:function(){throw new Error('tainted')},configurable:true});try{return [typeof new Date(0).toLocaleString('en-US'),typeof new Date(0).toLocaleDateString('en-US'),typeof new Date(0).toLocaleTimeString('en-US')].join('|')}finally{Object.defineProperty(Intl,'DateTimeFormat',{value:saved,writable:true,enumerable:false,configurable:true})}})()",
                "string|string|string",
            ),
            (
                "(function(){var out=[];try{BigInt.prototype.toLocaleString.call(1)}catch(e){out.push(e.name)}out.push(String(123n.toLocaleString('en-US')));return out.join('|')})()",
                "TypeError|123",
            ),
            (
                "(1234567.891).toLocaleString('en-US',{style:'currency',currency:'USD'})",
                "$1,234,567.89",
            ),
            (
                "(function(){var saved=Intl.NumberFormat;Object.defineProperty(Intl,'NumberFormat',{get:function(){throw new Error('tainted')},configurable:true});try{return [(1234.5).toLocaleString('en-US'),(1234n).toLocaleString('en-US')].join(',')}finally{Object.defineProperty(Intl,'NumberFormat',{value:saved,writable:true,enumerable:false,configurable:true})}})()",
                "1,234.5,1,234",
            ),
        ];
        for (source, expected) in rows {
            assert_eq!(eval(source), *expected, "{source}");
        }
    }
}
