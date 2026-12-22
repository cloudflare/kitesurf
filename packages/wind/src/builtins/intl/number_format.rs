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

use super::{
    BRAND_NUMBER_FORMAT, BOUND_SLOT, DEFAULT_LOCALE, Host, add_method, brand_state,
    canonicalize_locale_list, canonicalize_tag, finish_instance, get_option_enum,
    get_option_number, get_option_string, install_constructor, join_fields, make_array_owned,
    make_bound_function, new_object, object_proto, option_get, options_object, receiver_for_call,
    sorted_list, split_fields, to_bool, to_text,
};
use crate::builtins::{FALSE, R, arg, err, sval, with_roots};
use crate::error::ErrorKind;
use crate::value::Value;
use crate::vm::Vm;
use format::{Special, format_parsed_parts, format_parts, parse_math_value};
pub(super) use duration::install_duration_format;
pub(super) use format::{UnitFormatSpec, format_parts_for};

const DIGITS: &str = "adlm=𞥐𞥑𞥒𞥓𞥔𞥕𞥖𞥗𞥘𞥙 ahom=𑜰𑜱𑜲𑜳𑜴𑜵𑜶𑜷𑜸𑜹 arab=٠١٢٣٤٥٦٧٨٩ arabext=۰۱۲۳۴۵۶۷۸۹ bali=᭐᭑᭒᭓᭔᭕᭖᭗᭘᭙ beng=০১২৩৪৫৬৭৮৯ deva=०१२३४५६७८९ fullwide=０１２３４５６７８９ gujr=૦૧૨૩૪૫૬૭૮૯ guru=੦੧੨੩੪੫੬੭੮੯ hanidec=〇一二三四五六七八九 khmr=០១២៣៤៥៦៧៨៩ knda=೦೧೨೩೪೫೬೭೮೯ laoo=໐໑໒໓໔໕໖໗໘໙ latn=0123456789 mlym=൦൧൨൩൪൫൬൭൮൯ mymr=၀၁၂၃၄၅၆၇၈၉ orya=୦୧୨୩୪୫୬୭୮୯ tamldec=௦௧௨௩௪௫௬௭௮௯ telu=౦౧౨౩౪౫౬౭౮౯ thai=๐๑๒๓๔๕๖๗๘๙ tibt=༠༡༢༣༤༥༦༧༨༩ bhks=𑱐𑱑𑱒𑱓𑱔𑱕𑱖𑱗𑱘𑱙 brah=𑁦𑁧𑁨𑁩𑁪𑁫𑁬𑁭𑁮𑁯 cakm=𑄶𑄷𑄸𑄹𑄺𑄻𑄼𑄽𑄾𑄿 cham=꩐꩑꩒꩓꩔꩕꩖꩗꩘꩙ diak=𑥐𑥑𑥒𑥓𑥔𑥕𑥖𑥗𑥘𑥙 gara=𐵀𐵁𐵂𐵃𐵄𐵅𐵆𐵇𐵈𐵉 gong=𑶠𑶡𑶢𑶣𑶤𑶥𑶦𑶧𑶨𑶩 gonm=𑵐𑵑𑵒𑵓𑵔𑵕𑵖𑵗𑵘𑵙 gukh=𖄰𖄱𖄲𖄳𖄴𖄵𖄶𖄷𖄸𖄹 hmng=𖭐𖭑𖭒𖭓𖭔𖭕𖭖𖭗𖭘𖭙 hmnp=𞅀𞅁𞅂𞅃𞅄𞅅𞅆𞅇𞅈𞅉 java=꧐꧑꧒꧓꧔꧕꧖꧗꧘꧙ kali=꤀꤁꤂꤃꤄꤅꤆꤇꤈꤉ kawi=𑽐𑽑𑽒𑽓𑽔𑽕𑽖𑽗𑽘𑽙 krai=𖵰𖵱𖵲𖵳𖵴𖵵𖵶𖵷𖵸𖵹 lana=᪀᪁᪂᪃᪄᪅᪆᪇᪈᪉ lanatham=᪐᪑᪒᪓᪔᪕᪖᪗᪘᪙ lepc=᱀᱁᱂᱃᱄᱅᱆᱇᱈᱉ limb=᥆᥇᥈᥉᥊᥋᥌᥍᥎᥏ mathbold=𝟎𝟏𝟐𝟑𝟒𝟓𝟔𝟕𝟖𝟗 mathdbl=𝟘𝟙𝟚𝟛𝟜𝟝𝟞𝟟𝟠𝟡 mathmono=𝟶𝟷𝟸𝟹𝟺𝟻𝟼𝟽𝟾𝟿 mathsanb=𝟬𝟭𝟮𝟯𝟰𝟱𝟲𝟳𝟴𝟵 mathsans=𝟢𝟣𝟤𝟥𝟦𝟧𝟨𝟩𝟪𝟫 modi=𑙐𑙑𑙒𑙓𑙔𑙕𑙖𑙗𑙘𑙙 mong=᠐᠑᠒᠓᠔᠕᠖᠗᠘᠙ mroo=𖩠𖩡𖩢𖩣𖩤𖩥𖩦𖩧𖩨𖩩 mtei=꯰꯱꯲꯳꯴꯵꯶꯷꯸꯹ mymrepka=𑛚𑛛𑛜𑛝𑛞𑛟𑛠𑛡𑛢𑛣 mymrpao=𑛐𑛑𑛒𑛓𑛔𑛕𑛖𑛗𑛘𑛙 mymrshan=႐႑႒႓႔႕႖႗႘႙ mymrtlng=꧰꧱꧲꧳꧴꧵꧶꧷꧸꧹ nagm=𞓰𞓱𞓲𞓳𞓴𞓵𞓶𞓷𞓸𞓹 newa=𑑐𑑑𑑒𑑓𑑔𑑕𑑖𑑗𑑘𑑙 nkoo=߀߁߂߃߄߅߆߇߈߉ olck=᱐᱑᱒᱓᱔᱕᱖᱗᱘᱙ onao=𞗱𞗲𞗳𞗴𞗵𞗶𞗷𞗸𞗹𞗺 osma=𐒠𐒡𐒢𐒣𐒤𐒥𐒦𐒧𐒨𐒩 outlined=𜳰𜳱𜳲𜳳𜳴𜳵𜳶𜳷𜳸𜳹 rohg=𐴰𐴱𐴲𐴳𐴴𐴵𐴶𐴷𐴸𐴹 saur=꣐꣑꣒꣓꣔꣕꣖꣗꣘꣙ segment=🯰🯱🯲🯳🯴🯵🯶🯷🯸🯹 shrd=𑇐𑇑𑇒𑇓𑇔𑇕𑇖𑇗𑇘𑇙 sind=𑋰𑋱𑋲𑋳𑋴𑋵𑋶𑋷𑋸𑋹 sinh=෦෧෨෩෪෫෬෭෮෯ sora=𑃰𑃱𑃲𑃳𑃴𑃵𑃶𑃷𑃸𑃹 sund=᮰᮱᮲᮳᮴᮵᮶᮷᮸᮹ sunu=𑯰𑯱𑯲𑯳𑯴𑯵𑯶𑯷𑯸𑯹 takr=𑛀𑛁𑛂𑛃𑛄𑛅𑛆𑛇𑛈𑛉 talu=᧐᧑᧒᧓᧔᧕᧖᧗᧘᧙ tirh=𑓐𑓑𑓒𑓓𑓔𑓕𑓖𑓗𑓘𑓙 tnsa=𖫀𖫁𖫂𖫃𖫄𖫅𖫆𖫇𖫈𖫉 tols=𑷠𑷡𑷢𑷣𑷤𑷥𑷦𑷧𑷨𑷩 vaii=꘠꘡꘢꘣꘤꘥꘦꘧꘨꘩ wara=𑣠𑣡𑣢𑣣𑣤𑣥𑣦𑣧𑣨𑣩 wcho=𞋰𞋱𞋲𞋳𞋴𞋵𞋶𞋷𞋸𞋹";

pub(super) fn digit_map(system: &str) -> Vec<char> {
    if system == "latn" {
        return ('0'..='9').collect();
    }
    let prefix = format!("{system}=");
    for entry in DIGITS.split_ascii_whitespace() {
        if let Some(rest) = entry.strip_prefix(&prefix)
            && rest.chars().count() == 10
        {
            return rest.chars().collect();
        }
    }
    "0123456789".chars().collect()
}

pub(super) fn localize_digits(text: &str, map: &[char]) -> String {
    text.chars()
        .map(|ch| {
            if ch.is_ascii_digit() {
                map[(ch as u8 - b'0') as usize]
            } else {
                ch
            }
        })
        .collect()
}

pub(super) fn locale_separators(locale: &str) -> (String, String, bool) {
    let parsed = canonicalize_tag(locale);
    let language = parsed.as_ref().map(|l| l.language.as_str()).unwrap_or("en");
    let region = parsed
        .as_ref()
        .and_then(|l| l.region.clone())
        .unwrap_or_default();
    if language == "pt" && region == "PT" {
        return (",".to_owned(), "\u{a0}".to_owned(), false);
    }
    if language == "pl" {
        return (",".to_owned(), "\u{a0}".to_owned(), false);
    }
    let (decimal, group) = match language {
        "de" | "fr" | "es" | "it" | "pt" | "nl" | "cs" | "sk" | "hu" | "ro" | "id" | "vi"
        | "tr" | "da" | "fi" | "no" | "nb" | "nn" | "sv" | "is" | "hr" | "sr" | "sl" => (",", "."),
        "ar" | "fa" | "ur" | "ps" => ("\u{66b}", "\u{66c}"),
        _ => (".", ","),
    };
    (
        decimal.to_owned(),
        group.to_owned(),
        language == "en" && region == "IN",
    )
}

#[derive(Clone, Debug)]
struct Config {
    locale: String,
    numbering_system: String,
    style: String,
    currency: String,
    currency_display: String,
    currency_sign: String,
    unit: String,
    unit_display: String,
    min_int: u32,
    min_frac: u32,
    max_frac: u32,
    min_sig: u32,
    max_sig: u32,
    use_grouping: String,
    notation: String,
    compact_display: String,
    sign_display: String,
    rounding_increment: u32,
    rounding_mode: String,
    rounding_priority: String,
    trailing_zero: String,
}

impl Config {
    fn encode(&self) -> String {
        join_fields(&[
            self.locale.clone(),
            self.numbering_system.clone(),
            self.style.clone(),
            self.currency.clone(),
            self.currency_display.clone(),
            self.currency_sign.clone(),
            self.unit.clone(),
            self.unit_display.clone(),
            self.min_int.to_string(),
            self.min_frac.to_string(),
            self.max_frac.to_string(),
            format!("{}:{}", self.min_sig, self.max_sig),
            self.use_grouping.clone(),
            self.notation.clone(),
            self.compact_display.clone(),
            self.sign_display.clone(),
            format!(
                "{}:{}:{}:{}",
                self.rounding_increment,
                self.rounding_mode,
                self.rounding_priority,
                self.trailing_zero
            ),
        ])
    }
    fn decode(text: &str) -> Self {
        let fields = split_fields(text);
        let get = |index: usize| fields.get(index).cloned().unwrap_or_default();
        let sig = get(11);
        let sig: Vec<&str> = sig.split(':').collect();
        let rounding = get(16);
        let r: Vec<&str> = rounding.split(':').collect();
        let num = |v: &str| v.parse::<u32>().unwrap_or(0);
        Config {
            locale: get(0),
            numbering_system: get(1),
            style: get(2),
            currency: get(3),
            currency_display: get(4),
            currency_sign: get(5),
            unit: get(6),
            unit_display: get(7),
            min_int: num(&get(8)),
            min_frac: num(&get(9)),
            max_frac: num(&get(10)),
            min_sig: num(sig.first().copied().unwrap_or("0")),
            max_sig: num(sig.get(1).copied().unwrap_or("0")),
            use_grouping: get(12),
            notation: get(13),
            compact_display: get(14),
            sign_display: get(15),
            rounding_increment: num(r.first().copied().unwrap_or("1")),
            rounding_mode: r.get(1).copied().unwrap_or("halfExpand").to_owned(),
            rounding_priority: r.get(2).copied().unwrap_or("auto").to_owned(),
            trailing_zero: r.get(3).copied().unwrap_or("auto").to_owned(),
        }
    }
}

fn is_supported_numbering_system(value: &str) -> bool {
    sorted_list(super::NUMBERING_SYSTEMS).contains(&value)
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
    let units = sorted_list(super::UNITS);
    if let Some((left, right)) = value.split_once("-per-") {
        return !right.contains("-per-") && units.contains(&left) && units.contains(&right);
    }
    units.contains(&value)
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
    let locales = canonicalize_locale_list(vm, host, arg(args, 0))?;
    let options = options_object(vm, arg(args, 1))?;
    let _matcher = get_option_enum(vm, host, options, "localeMatcher", &["lookup", "best fit"])?;
    let numbering_option = get_option_string(vm, host, options, "numberingSystem")?;
    let requested = locales
        .first()
        .cloned()
        .unwrap_or_else(|| DEFAULT_LOCALE.to_owned());
    let parsed = canonicalize_tag(&requested).unwrap_or_default();
    let extension_nu = parsed.keyword("nu");
    let mut numbering_system = "latn".to_owned();
    if let Some(nu) = &extension_nu
        && is_supported_numbering_system(nu)
    {
        numbering_system = nu.clone();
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
    let style = get_option_enum(
        vm,
        host,
        options,
        "style",
        &["decimal", "percent", "currency", "unit"],
    )?
    .unwrap_or_else(|| "decimal".to_owned());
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
    let currency_display = get_option_enum(
        vm,
        host,
        options,
        "currencyDisplay",
        &["code", "symbol", "narrowSymbol", "name"],
    )?
    .unwrap_or_else(|| "symbol".to_owned());
    let currency_sign = get_option_enum(
        vm,
        host,
        options,
        "currencySign",
        &["standard", "accounting"],
    )?
    .unwrap_or_else(|| "standard".to_owned());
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
    let unit_display = get_option_enum(
        vm,
        host,
        options,
        "unitDisplay",
        &["short", "narrow", "long"],
    )?
    .unwrap_or_else(|| "short".to_owned());
    if style == "unit" && unit.is_empty() {
        return Err(err(ErrorKind::TypeError, "unit is required"));
    }
    let notation = get_option_enum(
        vm,
        host,
        options,
        "notation",
        &["standard", "scientific", "engineering", "compact"],
    )?
    .unwrap_or_else(|| "standard".to_owned());
    let min_int = get_option_number(vm, host, options, "minimumIntegerDigits", 1.0, 21.0)?
        .map_or(1, |value| value as u32);
    let min_frac_opt = get_option_number(vm, host, options, "minimumFractionDigits", 0.0, 100.0)?;
    let max_frac_opt = get_option_number(vm, host, options, "maximumFractionDigits", 0.0, 100.0)?;
    let min_sig_opt = get_option_number(vm, host, options, "minimumSignificantDigits", 1.0, 21.0)?;
    let max_sig_opt = get_option_number(vm, host, options, "maximumSignificantDigits", 1.0, 21.0)?;
    let rounding_increment =
        get_option_number(vm, host, options, "roundingIncrement", 1.0, 5000.0)?
            .map_or(1, |value| value as u32);
    const INCREMENTS: &[u32] = &[
        1, 2, 5, 10, 20, 25, 50, 100, 200, 250, 500, 1000, 2000, 2500, 5000,
    ];
    if !INCREMENTS.contains(&rounding_increment) {
        return Err(err(ErrorKind::RangeError, "invalid roundingIncrement"));
    }
    let rounding_mode = get_option_enum(
        vm,
        host,
        options,
        "roundingMode",
        &[
            "ceil",
            "floor",
            "expand",
            "trunc",
            "halfCeil",
            "halfFloor",
            "halfExpand",
            "halfEven",
            "halfTrunc",
        ],
    )?
    .unwrap_or_else(|| "halfExpand".to_owned());
    let rounding_priority = get_option_enum(
        vm,
        host,
        options,
        "roundingPriority",
        &["auto", "morePrecision", "lessPrecision"],
    )?
    .unwrap_or_else(|| "auto".to_owned());
    let trailing_zero = get_option_enum(
        vm,
        host,
        options,
        "trailingZeroDisplay",
        &["auto", "stripIfInteger"],
    )?
    .unwrap_or_else(|| "auto".to_owned());
    if rounding_increment != 1 {
        if rounding_priority != "auto" {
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
    let compact_display = get_option_enum(vm, host, options, "compactDisplay", &["short", "long"])?
        .unwrap_or_else(|| "short".to_owned());
    let use_grouping_default = if notation == "compact" {
        "min2"
    } else {
        "auto"
    };
    let use_grouping_value = option_get(vm, host, options, "useGrouping")?;
    let use_grouping = if use_grouping_value.is_undefined() {
        use_grouping_default.to_owned()
    } else if use_grouping_value.is_bool() {
        if to_bool(vm, use_grouping_value) {
            "always"
        } else {
            "false"
        }
        .to_owned()
    } else {
        let text = to_text(vm, host, use_grouping_value)?;
        let truthy = to_bool(vm, use_grouping_value);
        if text == "true" || text == "false" {
            use_grouping_default.to_owned()
        } else if text == "min2" || text == "auto" || text == "always" {
            text
        } else if !truthy || text == "false" {
            "false".to_owned()
        } else {
            return Err(err(ErrorKind::RangeError, "invalid useGrouping"));
        }
    };
    let sign_display = get_option_enum(
        vm,
        host,
        options,
        "signDisplay",
        &["auto", "always", "never", "exceptZero", "negative"],
    )?
    .unwrap_or_else(|| "auto".to_owned());
    let (default_min_frac, default_max_frac) = match (style.as_str(), notation.as_str()) {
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
        if rounding_priority == "auto" {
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
        if rounding_increment != 1 && max_frac != min_frac {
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
    let resolved_locale = resolved_locale.to_string();
    let config = Config {
        locale: resolved_locale,
        numbering_system,
        style,
        currency,
        currency_display,
        currency_sign,
        unit,
        unit_display,
        min_int,
        min_frac,
        max_frac,
        min_sig,
        max_sig,
        use_grouping,
        notation,
        compact_display,
        sign_display,
        rounding_increment,
        rounding_mode,
        rounding_priority,
        trailing_zero,
    };
    finish_instance(vm, receiver, BRAND_NUMBER_FORMAT, &config.encode())
}

fn format_getter(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let (id, _) = brand_state(vm, host, this, BRAND_NUMBER_FORMAT)?;
    make_bound_function(vm, id, BOUND_SLOT, number_format_format_call, this, "", 1)
}
fn number_format_format_call(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, host, this, BRAND_NUMBER_FORMAT)?;
    let config = Config::decode(&state);
    format_value(vm, host, &config, arg(args, 0))
}
fn format_value(vm: &mut Vm, host: Host<'_>, config: &Config, value: Value) -> R<Value> {
    let (parts, _) = format_parts(vm, host, config, value)?;
    let joined: String = parts.iter().map(|(_, text)| text.as_str()).collect();
    Ok(sval(vm, &joined))
}

// Prototype and static methods.

fn resolved_options(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, host, this, BRAND_NUMBER_FORMAT)?;
    let config = Config::decode(&state);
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
        put(vm, "style", &config.style)?;
        if config.style == "currency" {
            put(vm, "currency", &config.currency)?;
            put(vm, "currencyDisplay", &config.currency_display)?;
            put(vm, "currencySign", &config.currency_sign)?;
        }
        if config.style == "unit" {
            put(vm, "unit", &config.unit)?;
            put(vm, "unitDisplay", &config.unit_display)?;
        }
        super::set_data_prop(
            vm,
            value,
            "minimumIntegerDigits",
            Value::from_i32(config.min_int as i32),
        )?;
        if config.rounding_priority != "auto" || config.max_sig == 0 {
            super::set_data_prop(
                vm,
                value,
                "minimumFractionDigits",
                Value::from_i32(config.min_frac as i32),
            )?;
            super::set_data_prop(
                vm,
                value,
                "maximumFractionDigits",
                Value::from_i32(config.max_frac as i32),
            )?;
        }
        if config.max_sig > 0 {
            super::set_data_prop(
                vm,
                value,
                "minimumSignificantDigits",
                Value::from_i32(config.min_sig as i32),
            )?;
            super::set_data_prop(
                vm,
                value,
                "maximumSignificantDigits",
                Value::from_i32(config.max_sig as i32),
            )?;
        }
        if config.use_grouping == "false" {
            super::set_data_prop(vm, value, "useGrouping", FALSE)?;
        } else {
            put(vm, "useGrouping", &config.use_grouping)?;
        }
        put(vm, "notation", &config.notation)?;
        if config.notation == "compact" {
            put(vm, "compactDisplay", &config.compact_display)?;
        }
        put(vm, "signDisplay", &config.sign_display)?;
        super::set_data_prop(
            vm,
            value,
            "roundingIncrement",
            Value::from_i32(config.rounding_increment as i32),
        )?;
        put(vm, "roundingMode", &config.rounding_mode)?;
        put(vm, "roundingPriority", &config.rounding_priority)?;
        put(vm, "trailingZeroDisplay", &config.trailing_zero)?;
        Ok(value)
    })
}
fn format_to_parts(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, host, this, BRAND_NUMBER_FORMAT)?;
    let config = Config::decode(&state);
    let (parts, _) = format_parts(vm, host, &config, arg(args, 0))?;
    parts_to_array(vm, parts)
}
fn parts_to_array(vm: &mut Vm, parts: Vec<(String, String)>) -> R<Value> {
    with_roots(vm, |vm| {
        let mut values = Vec::with_capacity(parts.len());
        for (kind, text) in parts {
            let id = new_object(vm, object_proto(vm));
            let object = Value::from_object(id);
            vm.root_temp(object);
            let kind_value = sval(vm, &kind);
            vm.root_temp(kind_value);
            super::set_data_prop(vm, object, "type", kind_value)?;
            let text_value = sval(vm, &text);
            vm.root_temp(text_value);
            super::set_data_prop(vm, object, "value", text_value)?;
            values.push(object);
        }
        make_array_owned(vm, values)
    })
}
fn parity_separator(config: &Config) -> &'static str {
    let parsed = canonicalize_tag(&config.locale);
    let language = parsed
        .as_ref()
        .map(|locale| locale.language.as_str())
        .unwrap_or("en");
    if language == "pt" {
        return " - ";
    }
    if language == "en" && config.style == "decimal" {
        return "–";
    }
    " – "
}
fn format_range(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, host, this, BRAND_NUMBER_FORMAT)?;
    let config = Config::decode(&state);
    let start_value = arg(args, 0);
    let end_value = arg(args, 1);
    if start_value.is_undefined() || end_value.is_undefined() {
        return Err(err(ErrorKind::TypeError, "formatRange requires two values"));
    }
    let start = parse_math_value(vm, host, start_value)?;
    let end = parse_math_value(vm, host, end_value)?;
    if matches!(start.special, Some(Special::Nan)) || matches!(end.special, Some(Special::Nan)) {
        return Err(err(ErrorKind::RangeError, "formatRange cannot format NaN"));
    }
    let start_parts = format_parsed_parts(&config, &start);
    let end_parts = format_parsed_parts(&config, &end);
    if start_parts == end_parts {
        let mut parts = vec![("approximatelySign".to_owned(), "~".to_owned())];
        parts.extend(start_parts);
        return Ok(sval(vm, &concat_parts(&parts)));
    }
    let (low, high, low_parts, high_parts) = if start.approx <= end.approx {
        (&start, &end, start_parts, end_parts)
    } else {
        (&end, &start, end_parts, start_parts)
    };
    let _ = (low, high);
    let mut low_parts = low_parts;
    let mut high_parts = high_parts;
    let mut low_sign_prefix: Vec<(String, String)> = Vec::new();
    if config.sign_display != "auto" {
        while matches!(
            high_parts.first().map(|(kind, _)| kind.as_str()),
            Some("plusSign" | "minusSign")
        ) {
            high_parts.remove(0);
        }
        while matches!(
            low_parts.first().map(|(kind, _)| kind.as_str()),
            Some("plusSign" | "minusSign")
        ) {
            low_sign_prefix.push(low_parts.remove(0));
        }
    }
    let suffix_len = common_suffix_len(&low_parts, &high_parts);
    let shared_suffix = if suffix_len > 0 {
        let start = low_parts.len() - suffix_len;
        let suffix = low_parts[start..].to_vec();
        low_parts.truncate(start);
        high_parts.truncate(high_parts.len() - suffix_len);
        suffix
    } else {
        Vec::new()
    };
    let prefix_len = if config.sign_display != "auto" {
        common_prefix_len(&low_parts, &high_parts)
    } else {
        0
    };
    let mut shared_prefix = low_sign_prefix;
    if prefix_len > 0 {
        shared_prefix.extend(low_parts[..prefix_len].iter().cloned());
    }
    if prefix_len > 0 {
        low_parts.drain(..prefix_len);
        high_parts.drain(..prefix_len);
    }
    let separator = if config.sign_display != "auto" && prefix_len > 0 && shared_suffix.is_empty() {
        "–"
    } else {
        parity_separator(&config)
    };
    let mut out = shared_prefix;
    out.extend(low_parts);
    out.push(("literal".to_owned(), separator.to_owned()));
    out.extend(high_parts);
    out.extend(shared_suffix);
    Ok(sval(vm, &concat_parts(&out)))
}
fn common_prefix_len(a: &[(String, String)], b: &[(String, String)]) -> usize {
    let mut len = 0;
    while len < a.len() && len < b.len() && a[len] == b[len] {
        len += 1;
    }
    len
}
fn common_suffix_len(a: &[(String, String)], b: &[(String, String)]) -> usize {
    let mut len = 0;
    while len < a.len() && len < b.len() && a[a.len() - 1 - len] == b[b.len() - 1 - len] {
        len += 1;
    }
    len
}
fn concat_parts(parts: &[(String, String)]) -> String {
    parts.iter().map(|(_, text)| text.as_str()).collect()
}
fn format_range_to_parts(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, host, this, BRAND_NUMBER_FORMAT)?;
    let config = Config::decode(&state);
    let start_value = arg(args, 0);
    let end_value = arg(args, 1);
    if start_value.is_undefined() || end_value.is_undefined() {
        return Err(err(
            ErrorKind::TypeError,
            "formatRangeToParts requires two values",
        ));
    }
    let start = parse_math_value(vm, host, start_value)?;
    let end = parse_math_value(vm, host, end_value)?;
    if matches!(start.special, Some(Special::Nan)) || matches!(end.special, Some(Special::Nan)) {
        return Err(err(
            ErrorKind::RangeError,
            "formatRangeToParts cannot format NaN",
        ));
    }
    let start_parts = format_parsed_parts(&config, &start);
    let end_parts = format_parsed_parts(&config, &end);
    if start_parts == end_parts {
        let mut sourced: Vec<(String, String, &'static str)> =
            vec![("approximatelySign".to_owned(), "~".to_owned(), "shared")];
        for (kind, text) in start_parts {
            sourced.push((kind, text, "shared"));
        }
        return sourced_parts_to_array(vm, sourced);
    }
    let (low, high, low_parts, high_parts) = if start.approx <= end.approx {
        (&start, &end, start_parts, end_parts)
    } else {
        (&end, &start, end_parts, start_parts)
    };
    let _ = (low, high);
    let mut low_parts = low_parts;
    let mut high_parts = high_parts;
    let mut low_sign_prefix: Vec<(String, String)> = Vec::new();
    if config.sign_display != "auto" {
        while matches!(
            high_parts.first().map(|(kind, _)| kind.as_str()),
            Some("plusSign" | "minusSign")
        ) {
            high_parts.remove(0);
        }
        while matches!(
            low_parts.first().map(|(kind, _)| kind.as_str()),
            Some("plusSign" | "minusSign")
        ) {
            low_sign_prefix.push(low_parts.remove(0));
        }
    }
    let suffix_len = common_suffix_len(&low_parts, &high_parts);
    let shared_suffix = if suffix_len > 0 {
        let start = low_parts.len() - suffix_len;
        let suffix = low_parts[start..].to_vec();
        low_parts.truncate(start);
        high_parts.truncate(high_parts.len() - suffix_len);
        suffix
    } else {
        Vec::new()
    };
    let prefix_len = if config.sign_display != "auto" {
        common_prefix_len(&low_parts, &high_parts)
    } else {
        0
    };
    let mut shared_prefix = low_sign_prefix;
    if prefix_len > 0 {
        shared_prefix.extend(low_parts[..prefix_len].iter().cloned());
    }
    if prefix_len > 0 {
        low_parts.drain(..prefix_len);
        high_parts.drain(..prefix_len);
    }
    let separator = if config.sign_display != "auto" && prefix_len > 0 && shared_suffix.is_empty() {
        "–"
    } else {
        parity_separator(&config)
    };
    let mut sourced: Vec<(String, String, &'static str)> = Vec::new();
    for (kind, text) in shared_prefix {
        sourced.push((kind, text, "shared"));
    }
    for (kind, text) in low_parts {
        sourced.push((kind, text, "startRange"));
    }
    sourced.push(("literal".to_owned(), separator.to_owned(), "shared"));
    for (kind, text) in high_parts {
        sourced.push((kind, text, "endRange"));
    }
    for (kind, text) in shared_suffix {
        sourced.push((kind, text, "shared"));
    }
    sourced_parts_to_array(vm, sourced)
}
fn sourced_parts_to_array(vm: &mut Vm, parts: Vec<(String, String, &'static str)>) -> R<Value> {
    with_roots(vm, |vm| {
        let mut values = Vec::with_capacity(parts.len());
        for (kind, text, source) in parts {
            let id = new_object(vm, object_proto(vm));
            let object = Value::from_object(id);
            vm.root_temp(object);
            let kind_value = sval(vm, &kind);
            vm.root_temp(kind_value);
            super::set_data_prop(vm, object, "type", kind_value)?;
            let text_value = sval(vm, &text);
            vm.root_temp(text_value);
            super::set_data_prop(vm, object, "value", text_value)?;
            let source_value = sval(vm, source);
            vm.root_temp(source_value);
            super::set_data_prop(vm, object, "source", source_value)?;
            values.push(object);
        }
        make_array_owned(vm, values)
    })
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
