// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Likely subtags and locale-info data for `Intl.Locale`.

const LIKELY: &str = "und:en:Latn:US en:en:Latn:US en_Shaw:en:Shaw:GB en_Arab:en:Arab:US en_Latn:en:Latn:US zh:zh:Hans:CN zh_TW:zh:Hant:TW zh_HK:zh:Hant:HK zh_MO:zh:Hant:MO zh_Hani:zh:Hani:CN zh_Hant:zh:Hant:TW ja:ja:Jpan:JP ko:ko:Kore:KR th:th:Thai:TH ru:ru:Cyrl:RU de:de:Latn:DE fr:fr:Latn:FR es:es:Latn:ES it:it:Latn:IT pt:pt:Latn:PT ar:ar:Arab:EG he:he:Hebr:IL hi:hi:Deva:IN bn:bn:Beng:BD ta:ta:Taml:IN te:te:Telu:IN ml:ml:Mlym:IN gu:gu:Gujr:IN pa:pa:Guru:IN ur:ur:Arab:PK fa:fa:Arab:IR tr:tr:Latn:TR vi:vi:Latn:VN id:id:Latn:ID ms:ms:Latn:MY fil:fil:Latn:PH sv:sv:Latn:SE no:no:Latn:NO nb:nb:Latn:NO nn:nn:Latn:NO da:da:Latn:DK fi:fi:Latn:FI nl:nl:Latn:NL pl:pl:Latn:PL cs:cs:Latn:CZ sk:sk:Latn:SK hu:hu:Latn:HU ro:ro:Latn:RO bg:bg:Cyrl:BG el:el:Grek:GR uk:uk:Cyrl:UA sr:sr:Cyrl:RS hr:hr:Latn:HR bs:bs:Latn:BA sl:sl:Latn:SI mk:mk:Cyrl:MK be:be:Cyrl:BY kk:kk:Cyrl:KZ ky:ky:Cyrl:KG uz:uz:Latn:UZ az:az:Latn:AZ hy:hy:Armn:AM hyw:hyw:Armn:AM aa:aa:Latn:ET ka:ka:Geor:GE am:am:Ethi:ET sw:sw:Latn:TZ af:af:Latn:ZA sa:sa:Deva:IN ps:ps:Arab:AF tg:tg:Cyrl:TJ mn:mn:Cyrl:MN my:my:Mymr:MM km:km:Khmr:KH lo:lo:Laoo:LA ne:ne:Deva:NP si:si:Sinh:LK ku:ku:Latn:TR pap:pap:Latn:CW aae:aae:Latn:IT hak:hak:Hans:CN hsn:hsn:Hans:CN jbo:jbo:Latn:001 gss:gss:Latn:GR und_Thai:th:Thai:TH und_Cyrl:bg:Cyrl:BG und_Arab:ar:Arab:EG und_Latn:en:Latn:US und_Hani:zh:Hani:CN und_Armn:hy:Armn:AM und_Geor:ka:Geor:GE und_US:en:Latn:US und_419:es:Latn:419 und_AT:de:Latn:AT und_GB:en:Latn:GB und_AQ:en:Latn:AQ und_150:en:Latn:150 und_DE:de:Latn:DE und_CW:pap:Latn:CW";

#[optimize(size)]
pub(in super::super) fn canonicalize_grandfathered_variants(loc: &mut super::super::LocaleId) {
    const ALIASES: &[(&str, &str, &str)] = &[
        ("art", "lojban", "jbo"),
        ("cel", "gaulish", "xtg"),
        ("zh", "guoyu", "zh"),
        ("zh", "hakka", "hak"),
        ("zh", "xiang", "hsn"),
    ];
    for &(language, variant, replacement) in ALIASES {
        if loc.language == language && loc.variants.iter().any(|existing| existing == variant) {
            loc.language = replacement.to_owned();
            loc.variants.retain(|existing| existing != variant);
            break;
        }
    }
}
#[optimize(size)]
fn likely_entry(
    language: &str,
    script: Option<&str>,
    region: Option<&str>,
) -> Option<(String, String, String)> {
    let mut best: Option<(usize, String, String, String)> = None;
    for entry in LIKELY.split_ascii_whitespace() {
        let mut parts = entry.split(':');
        let key = parts.next()?;
        let result_language = parts.next()?;
        let result_script = parts.next()?;
        let result_region = parts.next()?;
        let (key_lang, key_script, key_region) = match key.split_once('_') {
            Some((lang, tag)) if tag.len() == 4 && super::super::is_alpha(tag) => {
                (lang, Some(tag), None)
            }
            Some((lang, tag)) => (lang, None, Some(tag)),
            None => (key, None, None),
        };
        let lang_ok = key_lang == language
            || (key_lang == "und"
                && (language == "und" || key_script.is_some() || key_region.is_some()));
        let script_ok = key_script.is_none_or(|value| script == Some(value));
        let region_ok = key_region.is_none_or(|value| region == Some(value));
        if !lang_ok || !script_ok || !region_ok {
            continue;
        }
        let score = usize::from(key_script.is_some()) * 2
            + usize::from(key_region.is_some())
            + usize::from(key_lang != "und")
            + usize::from(key_lang == language && language != "und") * 2;
        let candidate = (
            score,
            result_language.to_owned(),
            result_script.to_owned(),
            result_region.to_owned(),
        );
        if best.as_ref().is_none_or(|current| candidate.0 > current.0) {
            best = Some(candidate);
        }
    }
    best.map(|(_, language, script, region)| (language, script, region))
}
#[optimize(size)]
pub(in super::super) fn maximize_id(mut loc: super::super::LocaleId) -> super::super::LocaleId {
    let script = loc.script.clone();
    let region = loc.region.clone();
    if let Some((language, likely_script, likely_region)) =
        likely_entry(&loc.language, script.as_deref(), region.as_deref())
    {
        if loc.language == "und" && language != "und" {
            loc.language = language;
        }
        if loc.script.is_none() {
            loc.script = Some(likely_script);
        }
        if loc.region.is_none() {
            loc.region = Some(likely_region);
        }
    } else if loc.language == "und" {
        if let Some(script) = &loc.script {
            let mapped = match script.as_str() {
                "Thai" => Some(("th", "TH")),
                "Cyrl" => Some(("bg", "BG")),
                "Arab" => Some(("ar", "EG")),
                "Hani" => Some(("zh", "CN")),
                "Hans" => Some(("zh", "CN")),
                _ => None,
            };
            if let Some((lang, reg)) = mapped {
                loc.language = lang.to_owned();
                if loc.region.is_none() {
                    loc.region = Some(reg.to_owned());
                }
            }
        } else if let Some(region) = &loc.region {
            let mapped = match region.as_str() {
                "419" => Some(("es", "Latn")),
                "US" => Some(("en", "Latn")),
                "AT" => Some(("de", "Latn")),
                "GB" => Some(("en", "Latn")),
                "AQ" => Some(("en", "Latn")),
                "150" => Some(("en", "Latn")),
                "DE" => Some(("de", "Latn")),
                _ => None,
            };
            if let Some((lang, scr)) = mapped {
                loc.language = lang.to_owned();
                loc.script = Some(scr.to_owned());
            }
        }
    }
    loc
}
#[optimize(size)]
pub(in super::super) fn minimize_id(loc: super::super::LocaleId) -> super::super::LocaleId {
    let max = maximize_id(loc.clone());
    let Some(script) = max.script.clone() else {
        return max;
    };
    let Some(region) = max.region.clone() else {
        return max;
    };
    let make = |language: &str, script: Option<String>, region: Option<String>| {
        let mut trial = max.clone();
        trial.language = language.to_owned();
        trial.script = script;
        trial.region = region;
        trial
    };
    for trial in [
        make(&max.language, None, None),
        make(&max.language, None, Some(region.clone())),
        make(&max.language, Some(script.clone()), None),
    ] {
        if maximize_id(trial.clone()).to_string() == max.to_string() {
            return trial;
        }
    }
    max
}
#[optimize(size)]
pub(in super::super) fn calendars_for_locale(loc: &super::super::LocaleId) -> Vec<String> {
    if let Some(value) = loc.keyword("ca") {
        return vec![value];
    }
    match region_preference(loc).as_str() {
        "TH" => vec!["buddhist".to_owned(), "gregory".to_owned()],
        "JP" => vec!["japanese".to_owned(), "gregory".to_owned()],
        "IN" => vec!["indian".to_owned(), "gregory".to_owned()],
        "IR" => vec!["persian".to_owned(), "gregory".to_owned()],
        _ => vec!["gregory".to_owned()],
    }
}
#[optimize(size)]
pub(in super::super) fn collations_for_locale(loc: &super::super::LocaleId) -> Vec<String> {
    if let Some(value) = loc.keyword("co") {
        return vec![value];
    }
    let mut list: Vec<&str> = match loc.language.as_str() {
        "ar" => vec!["compat", "emoji", "eor"],
        "de" => vec!["emoji", "eor", "phonebk"],
        "es" => vec!["emoji", "eor", "trad"],
        "hi" => vec!["direct", "emoji", "eor"],
        "ko" => vec!["emoji", "eor", "searchjl"],
        "ln" => vec!["emoji", "eor", "phonetic"],
        "si" => vec!["dict", "emoji", "eor"],
        "sv" => vec!["emoji", "eor", "reformed"],
        "zh" => vec![
            "big5han", "emoji", "eor", "gb2312", "pinyin", "stroke", "unihan", "zhuyin",
        ],
        "und" => vec!["emoji", "eor"],
        _ => return vec!["emoji".to_owned(), "eor".to_owned()],
    };
    crate::cold_sort::cold_sort_strs(&mut list);
    list.into_iter().map(str::to_owned).collect()
}
#[optimize(size)]
pub(in super::super) fn hour_cycles_for_locale(loc: &super::super::LocaleId) -> Vec<String> {
    if let Some(value) = loc.keyword("hc") {
        return vec![value];
    }
    let region = region_preference(loc);
    let cycle = match (loc.language.as_str(), region.as_str()) {
        ("fr", "CA") => "h23",
        ("en", "US") | ("en", "CA") | ("en", "PH") | ("en", "AU") => "h12",
        (_, "001") => "h23",
        (_, "ET") => "h12",
        (_, "BD") | (_, "IN") | (_, "PK") | (_, "MY") | (_, "GR") => "h12",
        (_, "US") | (_, "CA") | (_, "PH") | (_, "AU") | (_, "KR") => "h12",
        _ => "h23",
    };
    vec![cycle.to_owned()]
}
#[optimize(size)]
pub(in super::super) fn numbering_systems_for_locale(loc: &super::super::LocaleId) -> Vec<String> {
    if let Some(value) = loc.keyword("nu") {
        return vec![value];
    }
    match loc.language.as_str() {
        "ar" => vec!["arab".to_owned()],
        "fa" => vec!["arabext".to_owned()],
        _ => vec!["latn".to_owned()],
    }
}
#[optimize(size)]
fn region_preference(loc: &super::super::LocaleId) -> String {
    if let Some(value) = loc.keyword("rg") {
        let region = region_from_subdivision(&value);
        if !region.is_empty() {
            return region;
        }
    }
    if let Some(region) = &loc.region {
        return region.clone();
    }
    if let Some(value) = loc.keyword("sd") {
        let region = region_from_subdivision(&value);
        if !region.is_empty() {
            return region;
        }
    }
    maximize_id(loc.clone())
        .region
        .unwrap_or_else(|| "001".to_owned())
}
#[optimize(size)]
fn region_from_subdivision(value: &str) -> String {
    let lower = value.to_ascii_lowercase();
    if !lower.is_ascii() || lower.len() < 2 {
        return String::new();
    }
    let region = lower[..2].to_ascii_uppercase();
    if region.bytes().all(|byte| byte.is_ascii_alphabetic()) {
        region
    } else {
        String::new()
    }
}
#[optimize(size)]
pub(in super::super) fn week_info_for_locale(loc: &super::super::LocaleId) -> (i32, Vec<i32>) {
    let (first_day, weekend) = match region_preference(loc).as_str() {
        "US" | "CA" | "JP" => (7, vec![6, 7]),
        "AF" => (6, vec![4, 5]),
        "IN" => (1, vec![7]),
        "IR" => (6, vec![5]),
        _ => (1, vec![6, 7]),
    };
    let first_day = match loc.keyword("fw").as_deref() {
        Some("mon") | Some("1") => 1,
        Some("tue") | Some("2") => 2,
        Some("wed") | Some("3") => 3,
        Some("thu") | Some("4") => 4,
        Some("fri") | Some("5") => 5,
        Some("sat") | Some("6") => 6,
        Some("sun") | Some("7") | Some("0") => 7,
        _ => first_day,
    };
    (first_day, weekend)
}
#[optimize(size)]
pub(in super::super) fn zones_for_region(region: &str) -> Vec<&'static str> {
    let mut list: Vec<&'static str> = match region {
        "US" => vec![
            "America/Chicago",
            "America/Denver",
            "America/Los_Angeles",
            "America/New_York",
        ],
        "GB" => vec!["Europe/London"],
        "DE" => vec!["Europe/Berlin"],
        "FR" => vec!["Europe/Paris"],
        "JP" => vec!["Asia/Tokyo"],
        "CN" => vec!["Asia/Shanghai"],
        "IN" => vec!["Asia/Kolkata"],
        "AU" => vec!["Australia/Sydney"],
        "CA" => vec!["America/Toronto"],
        _ => vec!["UTC"],
    };
    crate::cold_sort::cold_sort_strs(&mut list);
    list
}
