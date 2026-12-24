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

use std::rc::Rc;

use super::formatter::{self, choice, word};
use super::parts::{Parts, TaggedParts};
use super::{
    BRAND_NUMBER_FORMAT, DEFAULT_LOCALE, Host, add_method, alloc_intl_instance,
    canonicalize_locale_list, canonicalize_tag, default_proto, finish_instance, get_option_enum,
    get_option_number, get_option_string, get_prop, install_constructor, make_array_owned,
    make_bound_function, new_object, object_proto, option_get, options_object, receiver_for_call,
    tables, to_bool, to_text,
};
use crate::builtins::{FALSE, R, arg, err, sval, with_roots};
use crate::error::ErrorKind;
use crate::value::Value;
use crate::vm::Vm;
use decimal::Limits;
use format::{Special, parse_math_value};
pub(super) use duration::install_duration_format;
pub(super) use format::NumberFormatter;

const DIGITS: &str = "adlm=𞥐𞥑𞥒𞥓𞥔𞥕𞥖𞥗𞥘𞥙 ahom=𑜰𑜱𑜲𑜳𑜴𑜵𑜶𑜷𑜸𑜹 arab=٠١٢٣٤٥٦٧٨٩ arabext=۰۱۲۳۴۵۶۷۸۹ bali=᭐᭑᭒᭓᭔᭕᭖᭗᭘᭙ beng=০১২৩৪৫৬৭৮৯ deva=०१२३४५६७८९ fullwide=０１２３４５６７８９ gujr=૦૧૨૩૪૫૬૭૮૯ guru=੦੧੨੩੪੫੬੭੮੯ hanidec=〇一二三四五六七八九 khmr=០១២៣៤៥៦៧៨៩ knda=೦೧೨೩೪೫೬೭೮೯ laoo=໐໑໒໓໔໕໖໗໘໙ latn=0123456789 mlym=൦൧൨൩൪൫൬൭൮൯ mymr=၀၁၂၃၄၅၆၇၈၉ orya=୦୧୨୩୪୫୬୭୮୯ tamldec=௦௧௨௩௪௫௬௭௮௯ telu=౦౧౨౩౪౫౬౭౮౯ thai=๐๑๒๓๔๕๖๗๘๙ tibt=༠༡༢༣༤༥༦༧༨༩ bhks=𑱐𑱑𑱒𑱓𑱔𑱕𑱖𑱗𑱘𑱙 brah=𑁦𑁧𑁨𑁩𑁪𑁫𑁬𑁭𑁮𑁯 cakm=𑄶𑄷𑄸𑄹𑄺𑄻𑄼𑄽𑄾𑄿 cham=꩐꩑꩒꩓꩔꩕꩖꩗꩘꩙ diak=𑥐𑥑𑥒𑥓𑥔𑥕𑥖𑥗𑥘𑥙 gara=𐵀𐵁𐵂𐵃𐵄𐵅𐵆𐵇𐵈𐵉 gong=𑶠𑶡𑶢𑶣𑶤𑶥𑶦𑶧𑶨𑶩 gonm=𑵐𑵑𑵒𑵓𑵔𑵕𑵖𑵗𑵘𑵙 gukh=𖄰𖄱𖄲𖄳𖄴𖄵𖄶𖄷𖄸𖄹 hmng=𖭐𖭑𖭒𖭓𖭔𖭕𖭖𖭗𖭘𖭙 hmnp=𞅀𞅁𞅂𞅃𞅄𞅅𞅆𞅇𞅈𞅉 java=꧐꧑꧒꧓꧔꧕꧖꧗꧘꧙ kali=꤀꤁꤂꤃꤄꤅꤆꤇꤈꤉ kawi=𑽐𑽑𑽒𑽓𑽔𑽕𑽖𑽗𑽘𑽙 krai=𖵰𖵱𖵲𖵳𖵴𖵵𖵶𖵷𖵸𖵹 lana=᪀᪁᪂᪃᪄᪅᪆᪇᪈᪉ lanatham=᪐᪑᪒᪓᪔᪕᪖᪗᪘᪙ lepc=᱀᱁᱂᱃᱄᱅᱆᱇᱈᱉ limb=᥆᥇᥈᥉᥊᥋᥌᥍᥎᥏ mathbold=𝟎𝟏𝟐𝟑𝟒𝟓𝟔𝟕𝟖𝟗 mathdbl=𝟘𝟙𝟚𝟛𝟜𝟝𝟞𝟟𝟠𝟡 mathmono=𝟶𝟷𝟸𝟹𝟺𝟻𝟼𝟽𝟾𝟿 mathsanb=𝟬𝟭𝟮𝟯𝟰𝟱𝟲𝟳𝟴𝟵 mathsans=𝟢𝟣𝟤𝟥𝟦𝟧𝟨𝟩𝟪𝟫 modi=𑙐𑙑𑙒𑙓𑙔𑙕𑙖𑙗𑙘𑙙 mong=᠐᠑᠒᠓᠔᠕᠖᠗᠘᠙ mroo=𖩠𖩡𖩢𖩣𖩤𖩥𖩦𖩧𖩨𖩩 mtei=꯰꯱꯲꯳꯴꯵꯶꯷꯸꯹ mymrepka=𑛚𑛛𑛜𑛝𑛞𑛟𑛠𑛡𑛢𑛣 mymrpao=𑛐𑛑𑛒𑛓𑛔𑛕𑛖𑛗𑛘𑛙 mymrshan=႐႑႒႓႔႕႖႗႘႙ mymrtlng=꧰꧱꧲꧳꧴꧵꧶꧷꧸꧹ nagm=𞓰𞓱𞓲𞓳𞓴𞓵𞓶𞓷𞓸𞓹 newa=𑑐𑑑𑑒𑑓𑑔𑑕𑑖𑑗𑑘𑑙 nkoo=߀߁߂߃߄߅߆߇߈߉ olck=᱐᱑᱒᱓᱔᱕᱖᱗᱘᱙ onao=𞗱𞗲𞗳𞗴𞗵𞗶𞗷𞗸𞗹𞗺 osma=𐒠𐒡𐒢𐒣𐒤𐒥𐒦𐒧𐒨𐒩 outlined=𜳰𜳱𜳲𜳳𜳴𜳵𜳶𜳷𜳸𜳹 rohg=𐴰𐴱𐴲𐴳𐴴𐴵𐴶𐴷𐴸𐴹 saur=꣐꣑꣒꣓꣔꣕꣖꣗꣘꣙ segment=🯰🯱🯲🯳🯴🯵🯶🯷🯸🯹 shrd=𑇐𑇑𑇒𑇓𑇔𑇕𑇖𑇗𑇘𑇙 sind=𑋰𑋱𑋲𑋳𑋴𑋵𑋶𑋷𑋸𑋹 sinh=෦෧෨෩෪෫෬෭෮෯ sora=𑃰𑃱𑃲𑃳𑃴𑃵𑃶𑃷𑃸𑃹 sund=᮰᮱᮲᮳᮴᮵᮶᮷᮸᮹ sunu=𑯰𑯱𑯲𑯳𑯴𑯵𑯶𑯷𑯸𑯹 takr=𑛀𑛁𑛂𑛃𑛄𑛅𑛆𑛇𑛈𑛉 talu=᧐᧑᧒᧓᧔᧕᧖᧗᧘᧙ tirh=𑓐𑓑𑓒𑓓𑓔𑓕𑓖𑓗𑓘𑓙 tnsa=𖫀𖫁𖫂𖫃𖫄𖫅𖫆𖫇𖫈𖫉 tols=𑷠𑷡𑷢𑷣𑷤𑷥𑷦𑷧𑷨𑷩 vaii=꘠꘡꘢꘣꘤꘥꘦꘧꘨꘩ wara=𑣠𑣡𑣢𑣣𑣤𑣥𑣦𑣧𑣨𑣩 wcho=𞋰𞋱𞋲𞋳𞋴𞋵𞋶𞋷𞋸𞋹";

/// The options of a formatter as the constructor resolved them. An option that was not given
/// and has no default is empty. The text of all this is the state of the object.
struct Config {
    locale: String,
    numbering_system: String,
    style: &'static str,
    currency: String,
    currency_display: &'static str,
    currency_sign: &'static str,
    unit: String,
    unit_display: &'static str,
    use_grouping: &'static str,
    notation: &'static str,
    compact_display: &'static str,
    sign_display: &'static str,
    limits: Limits,
}

impl Config {
    /// The options that a formatter has when none is given.
    /// Other formatters start from these for the numbers in their results.
    fn plain(locale: &str, numbering_system: &str) -> Self {
        Self {
            locale: locale.to_owned(),
            numbering_system: numbering_system.to_owned(),
            style: "decimal",
            currency: String::new(),
            currency_display: "symbol",
            currency_sign: "standard",
            unit: String::new(),
            unit_display: "short",
            use_grouping: "auto",
            notation: "standard",
            compact_display: "short",
            sign_display: "auto",
            limits: Limits::DEFAULT,
        }
    }

    fn encode(&self) -> String {
        let limits = &self.limits;
        let mut state = [
            self.locale.as_str(),
            &self.numbering_system,
            self.style,
            &self.currency,
            self.currency_display,
            self.currency_sign,
            &self.unit,
            self.unit_display,
            self.use_grouping,
            self.notation,
            self.compact_display,
            self.sign_display,
            limits.mode,
            limits.priority,
            limits.trailing_zero,
        ]
        .join("\u{1f}");
        for number in [
            limits.min_int,
            limits.min_frac,
            limits.max_frac,
            limits.min_sig,
            limits.max_sig,
            limits.increment,
        ] {
            state.push('\u{1f}');
            state.push_str(&number.to_string());
        }
        state
    }

    fn decode(state: &str) -> Self {
        let mut fields = state.split('\u{1f}');
        let mut next = || fields.next().unwrap_or_default();
        let mut config = Self {
            locale: next().to_owned(),
            numbering_system: next().to_owned(),
            style: word(next()),
            currency: next().to_owned(),
            currency_display: word(next()),
            currency_sign: word(next()),
            unit: next().to_owned(),
            unit_display: word(next()),
            use_grouping: word(next()),
            notation: word(next()),
            compact_display: word(next()),
            sign_display: word(next()),
            limits: Limits {
                mode: word(next()),
                priority: word(next()),
                trailing_zero: word(next()),
                ..Limits::DEFAULT
            },
        };
        let mut next = || next().parse().unwrap_or(0);
        config.limits.min_int = next();
        config.limits.min_frac = next();
        config.limits.max_frac = next();
        config.limits.min_sig = next();
        config.limits.max_sig = next();
        config.limits.increment = next();
        config
    }
}

fn is_supported_numbering_system(value: &str) -> bool {
    tables::lists(super::NUMBERING_SYSTEMS, value)
}
fn valid_type_value(value: &str) -> bool {
    !value.is_empty()
        && value.split('-').all(|part| {
            (3..=8).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_alphanumeric())
        })
}
fn well_formed_currency(value: &str) -> bool {
    value.len() == 3 && value.bytes().all(|b| b.is_ascii_alphabetic())
}
fn well_formed_unit(value: &str) -> bool {
    let is_unit = |name| tables::lists(super::UNITS, name);
    match value.split_once("-per-") {
        Some((left, right)) => is_unit(left) && is_unit(right),
        None => is_unit(value),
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
    let receiver = receiver_for_call(vm, host, this, number_format_ctor, "NumberFormat", true)?;
    let config = resolve(vm, host, arg(args, 0), arg(args, 1))?;
    finish_instance(vm, receiver, BRAND_NUMBER_FORMAT, &config.encode())
}

fn resolve(vm: &mut Vm, host: Host<'_>, locales: Value, options: Value) -> R<Config> {
    let locales = canonicalize_locale_list(vm, host, locales)?;
    let options = options_object(vm, options)?;
    let _matcher = choice(vm, host, options, "localeMatcher", &["lookup", "best fit"])?;
    let numbering_option = get_option_string(vm, host, options, "numberingSystem")?;
    let requested = locales.first().map_or(DEFAULT_LOCALE, String::as_str);
    let parsed = canonicalize_tag(requested).unwrap_or_default();
    let mut numbering_system = "latn".to_owned();
    if let Some(nu) = parsed.keyword("nu")
        && is_supported_numbering_system(&nu)
    {
        numbering_system = nu;
    }
    if let Some(nu) = numbering_option {
        let lower = nu.to_ascii_lowercase();
        if !valid_type_value(&lower) {
            return Err(err(ErrorKind::RangeError, "invalid numberingSystem"));
        }
        if is_supported_numbering_system(&lower) {
            numbering_system = lower;
        }
    }
    let styles = &["decimal", "percent", "currency", "unit"];
    let style = choice(vm, host, options, "style", styles)?.unwrap_or("decimal");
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
    let displays = &["code", "symbol", "narrowSymbol", "name"];
    let currency_display = choice(vm, host, options, "currencyDisplay", displays)?;
    let signs = &["standard", "accounting"];
    let currency_sign = choice(vm, host, options, "currencySign", signs)?;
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
    let displays = &["short", "narrow", "long"];
    let unit_display = choice(vm, host, options, "unitDisplay", displays)?;
    if style == "unit" && unit.is_empty() {
        return Err(err(ErrorKind::TypeError, "unit is required"));
    }
    let notation = choice(vm, host, options, "notation", formatter::NOTATIONS)?;
    let notation = notation.unwrap_or("standard");
    let min_int = get_option_number(vm, host, options, "minimumIntegerDigits", 1.0, 21.0)?
        .map_or(1, |value| value as u32);
    let min_frac_opt = get_option_number(vm, host, options, "minimumFractionDigits", 0.0, 100.0)?;
    let max_frac_opt = get_option_number(vm, host, options, "maximumFractionDigits", 0.0, 100.0)?;
    let min_sig_opt = get_option_number(vm, host, options, "minimumSignificantDigits", 1.0, 21.0)?;
    let max_sig_opt = get_option_number(vm, host, options, "maximumSignificantDigits", 1.0, 21.0)?;
    let increment = get_option_number(vm, host, options, "roundingIncrement", 1.0, 5000.0)?
        .map_or(1, |value| value as u32);
    const INCREMENTS: &[u32] = &[
        1, 2, 5, 10, 20, 25, 50, 100, 200, 250, 500, 1000, 2000, 2500, 5000,
    ];
    if !INCREMENTS.contains(&increment) {
        return Err(err(ErrorKind::RangeError, "invalid roundingIncrement"));
    }
    let mode = choice(vm, host, options, "roundingMode", formatter::ROUNDING_MODES)?;
    let priorities = formatter::ROUNDING_PRIORITIES;
    let priority = choice(vm, host, options, "roundingPriority", priorities)?.unwrap_or("auto");
    let trailing_zeros = formatter::TRAILING_ZEROS;
    let trailing_zero = choice(vm, host, options, "trailingZeroDisplay", trailing_zeros)?;
    if increment != 1 {
        if priority != "auto" {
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
    let compact_display = choice(vm, host, options, "compactDisplay", &["short", "long"])?;
    let use_grouping_default = match notation {
        "compact" => "min2",
        _ => "auto",
    };
    let use_grouping_value = option_get(vm, host, options, "useGrouping")?;
    let use_grouping = if use_grouping_value.is_undefined() {
        use_grouping_default
    } else if use_grouping_value.is_bool() {
        if to_bool(vm, use_grouping_value) {
            "always"
        } else {
            "false"
        }
    } else {
        let text = to_text(vm, host, use_grouping_value)?;
        match text.as_str() {
            "true" | "false" => use_grouping_default,
            "min2" | "auto" | "always" => word(&text),
            _ if !to_bool(vm, use_grouping_value) => "false",
            _ => return Err(err(ErrorKind::RangeError, "invalid useGrouping")),
        }
    };
    let displays = &["auto", "always", "never", "exceptZero", "negative"];
    let sign_display = choice(vm, host, options, "signDisplay", displays)?;
    let (default_min_frac, default_max_frac) = match (style, notation) {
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
        if priority == "auto" {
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
        if increment != 1 && max_frac != min_frac {
            return Err(err(
                ErrorKind::RangeError,
                "roundingIncrement requires equal fraction digits",
            ));
        }
        (min_frac, max_frac, 0, 0)
    };
    let mut resolved_locale = super::resolved_locale_id(&parsed);
    resolved_locale.keywords.retain(|(key, _)| key == "nu");
    if resolved_locale
        .keyword("nu")
        .is_some_and(|nu| !is_supported_numbering_system(&nu) || nu != numbering_system)
    {
        resolved_locale.remove_keyword("nu");
    }
    Ok(Config {
        locale: resolved_locale.to_string(),
        numbering_system,
        style,
        currency,
        currency_display: currency_display.unwrap_or("symbol"),
        currency_sign: currency_sign.unwrap_or("standard"),
        unit,
        unit_display: unit_display.unwrap_or("short"),
        use_grouping,
        notation,
        compact_display: compact_display.unwrap_or("short"),
        sign_display: sign_display.unwrap_or("auto"),
        limits: Limits {
            min_int,
            min_frac,
            max_frac,
            min_sig,
            max_sig,
            increment,
            mode: mode.unwrap_or("halfExpand"),
            priority,
            trailing_zero: trailing_zero.unwrap_or("auto"),
        },
    })
}

fn formatter_of(vm: &mut Vm, host: Host<'_>, this: Value) -> R<Rc<NumberFormatter>> {
    formatter::resolved(vm, host, this, BRAND_NUMBER_FORMAT, NumberFormatter::read)
}
fn format_getter(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let (id, _) = formatter::branded(vm, host, this, BRAND_NUMBER_FORMAT)?;
    make_bound_function(vm, id, number_format_format_call, 1)
}
fn number_format_format_call(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let formatter = formatter_of(vm, host, this)?;
    let number = parse_math_value(vm, host, arg(args, 0))?;
    Ok(formatter.format(&number).into_value(vm))
}

/// Formats a Number or BigInt as a new formatter would. It only becomes an object if the page
/// could notice that, because `toLocaleString` runs in loops and the object is garbage at once.
pub(crate) fn to_locale_string(
    vm: &mut Vm,
    host: Host<'_>,
    value: Value,
    locales: Value,
    options: Value,
) -> R<Value> {
    let state = resolve(vm, host, locales, options)?.encode();
    let proto = default_proto(vm, host, "NumberFormat")?;
    if formatter::has_builtin_format(vm, proto, format_getter) {
        let number = parse_math_value(vm, host, value)?;
        let formatter = formatter::recall_state(&state, NumberFormatter::read);
        return Ok(formatter.format(&number).into_value(vm));
    }
    let formatter = alloc_intl_instance(vm, proto, BRAND_NUMBER_FORMAT, &state)?;
    vm.root_temp(formatter);
    let format = get_prop(vm, host, formatter, "format")?;
    vm.root_temp(format);
    vm.call_value(format, formatter, &[value], host)
}

// Prototype and static methods.

fn resolved_options(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let formatter = formatter_of(vm, host, this)?;
    let config = &formatter.config;
    let limits = &config.limits;
    with_roots(vm, |vm| {
        let id = new_object(vm, object_proto(vm));
        let value = Value::from_object(id);
        vm.root_temp(value);
        let put = |vm: &mut Vm, name: &str, text: &str| -> R<()> {
            let item = sval(vm, text);
            vm.root_temp(item);
            super::set_data_prop(vm, value, name, item)
        };
        put(vm, "locale", &config.locale)?;
        put(vm, "numberingSystem", &config.numbering_system)?;
        put(vm, "style", config.style)?;
        if config.style == "currency" {
            put(vm, "currency", &config.currency)?;
            put(vm, "currencyDisplay", config.currency_display)?;
            put(vm, "currencySign", config.currency_sign)?;
        }
        if config.style == "unit" {
            put(vm, "unit", &config.unit)?;
            put(vm, "unitDisplay", config.unit_display)?;
        }
        super::set_data_prop(
            vm,
            value,
            "minimumIntegerDigits",
            Value::from_i32(limits.min_int as i32),
        )?;
        if limits.priority != "auto" || limits.max_sig == 0 {
            super::set_data_prop(
                vm,
                value,
                "minimumFractionDigits",
                Value::from_i32(limits.min_frac as i32),
            )?;
            super::set_data_prop(
                vm,
                value,
                "maximumFractionDigits",
                Value::from_i32(limits.max_frac as i32),
            )?;
        }
        if limits.max_sig > 0 {
            super::set_data_prop(
                vm,
                value,
                "minimumSignificantDigits",
                Value::from_i32(limits.min_sig as i32),
            )?;
            super::set_data_prop(
                vm,
                value,
                "maximumSignificantDigits",
                Value::from_i32(limits.max_sig as i32),
            )?;
        }
        if config.use_grouping == "false" {
            super::set_data_prop(vm, value, "useGrouping", FALSE)?;
        } else {
            put(vm, "useGrouping", config.use_grouping)?;
        }
        put(vm, "notation", config.notation)?;
        if config.notation == "compact" {
            put(vm, "compactDisplay", config.compact_display)?;
        }
        put(vm, "signDisplay", config.sign_display)?;
        super::set_data_prop(
            vm,
            value,
            "roundingIncrement",
            Value::from_i32(limits.increment as i32),
        )?;
        put(vm, "roundingMode", limits.mode)?;
        put(vm, "roundingPriority", limits.priority)?;
        put(vm, "trailingZeroDisplay", limits.trailing_zero)?;
        Ok(value)
    })
}
fn format_to_parts(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let formatter = formatter_of(vm, host, this)?;
    let number = parse_math_value(vm, host, arg(args, 0))?;
    formatter.format(&number).to_array(vm)
}
fn parity_separator(formatter: &NumberFormatter) -> &'static str {
    match formatter.locale.language.as_str() {
        "pt" => " - ",
        "en" if formatter.config.style == "decimal" => "–",
        _ => " – ",
    }
}
fn range_parts(
    vm: &mut Vm,
    host: Host<'_>,
    this: Value,
    args: &[Value],
    method: &str,
) -> R<TaggedParts> {
    let formatter = formatter_of(vm, host, this)?;
    let start_value = arg(args, 0);
    let end_value = arg(args, 1);
    if start_value.is_undefined() || end_value.is_undefined() {
        let message = format!("{method} requires two values");
        return Err(err(ErrorKind::TypeError, &message));
    }
    let start = parse_math_value(vm, host, start_value)?;
    let end = parse_math_value(vm, host, end_value)?;
    if matches!(start.special, Some(Special::Nan)) || matches!(end.special, Some(Special::Nan)) {
        let message = format!("{method} cannot format NaN");
        return Err(err(ErrorKind::RangeError, &message));
    }
    let start_parts = formatter.format(&start);
    let end_parts = formatter.format(&end);
    Ok(if start_parts == end_parts {
        let mut out = TaggedParts::default();
        out.push("approximatelySign", "~", SHARED);
        out.copy(&start_parts, 0..start_parts.len(), SHARED);
        out
    } else if start.approx <= end.approx {
        join_range(&formatter, &start_parts, &end_parts)
    } else {
        join_range(&formatter, &end_parts, &start_parts)
    })
}
const SHARED: Option<&str> = Some("shared");
/// Writes what both numbers have in common once, as a currency or a unit after the second one.
/// With a sign display that is not automatic, that includes what comes before the numbers.
fn join_range(formatter: &NumberFormatter, low: &Parts, high: &Parts) -> TaggedParts {
    let shares_start = formatter.config.sign_display != "auto";
    let signs = |parts: &Parts| {
        let is_sign = |part: &(&str, &str)| matches!(part.0, "plusSign" | "minusSign");
        if shares_start {
            parts.iter().take_while(is_sign).count()
        } else {
            0
        }
    };
    let (mut low_start, mut high_start) = (signs(low), signs(high));
    let (mut low_end, mut high_end) = (low.len(), high.len());
    while low_end > low_start
        && high_end > high_start
        && low.get(low_end - 1) == high.get(high_end - 1)
    {
        low_end -= 1;
        high_end -= 1;
    }
    let after_signs = low_start;
    while shares_start
        && low_start < low_end
        && high_start < high_end
        && low.get(low_start) == high.get(high_start)
    {
        low_start += 1;
        high_start += 1;
    }
    let separator = if low_start > after_signs && low_end == low.len() {
        "–"
    } else {
        parity_separator(formatter)
    };
    let mut out = TaggedParts::default();
    out.copy(low, 0..low_start, SHARED);
    out.copy(low, low_start..low_end, Some("startRange"));
    out.push("literal", separator, SHARED);
    out.copy(high, high_start..high_end, Some("endRange"));
    out.copy(low, low_end..low.len(), SHARED);
    out
}
fn format_range(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let parts = range_parts(vm, host, this, args, "formatRange")?;
    Ok(parts.into_value(vm))
}
fn format_range_to_parts(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    range_parts(vm, host, this, args, "formatRangeToParts")?.to_array(vm, "source")
}
fn supported_locales_of(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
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
pub(super) fn install(vm: &mut Vm, intl: Value) {
    let proto = crate::builtins::alloc_proto(vm, object_proto(vm));
    let proto_value = Value::from_object(proto);
    vm.root_temp(proto_value);
    let ctor = install_constructor(vm, intl, "NumberFormat", number_format_ctor, proto, 0);
    super::define_proto_constructor(vm, proto, ctor);
    let pv = Value::from_object(proto);
    add_method(vm, pv, "resolvedOptions", resolved_options, 0);
    add_method(vm, pv, "formatToParts", format_to_parts, 1);
    add_method(vm, pv, "formatRange", format_range, 2);
    add_method(vm, pv, "formatRangeToParts", format_range_to_parts, 2);
    crate::builtins::object::add_accessor(vm, proto_value, "format", Some(format_getter), None);
    add_method(vm, ctor, "supportedLocalesOf", supported_locales_of, 1);
    super::define_to_string_tag(vm, proto, "Intl.NumberFormat");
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
