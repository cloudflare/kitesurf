// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CLDR 48 plural rules as compact text, and their form for formatters, which use the rules of
//! one language again and again.

use super::super::tables;

const LOCALE_MAP: &str = "af:1:2 ak:3:0 am:4:2 an:1:2 ar:5:2 ars:5:0 as:4:6 asa:1:0 ast:7:2 az:1:8 bal:1:1 be:9:a bem:1:0 bez:1:0 bg:1:2 bho:3:0 blo:b:c bm:2:0 bn:4:6 bo:2:0 br:d:0 brx:1:0 bs:e:2 ca:f:g ce:1:2 ceb:h:0 cgg:1:0 chr:1:0 ckb:1:0 cs:i:2 csw:3:0 cv:b:2 cy:j:k da:l:2 de:7:2 doi:4:0 dsb:m:2 dv:1:0 dz:2:0 ee:1:0 el:1:2 en:7:n eo:1:0 es:o:2 et:7:2 eu:1:2 fa:4:2 ff:p:0 fi:7:2 fil:h:1 fo:1:0 fr:q:1 fur:1:0 fy:7:2 ga:r:1 gd:s:t gl:7:2 gsw:1:2 gu:4:u guw:3:0 gv:v:0 ha:1:0 haw:1:0 he:w:2 hi:4:u hnj:2:0 hr:e:2 hsb:m:2 hu:1:x hy:p:1 ia:7:2 id:2:2 ie:7:2 ig:2:0 ii:2:0 io:7:0 is:y:2 it:f:z iu:A:0 ja:2:2 jbo:2:0 jgo:1:0 jmc:1:0 jv:2:0 ka:1:B kab:p:0 kaj:1:0 kcg:1:0 kde:2:0 kea:2:0 kk:1:C kkj:1:0 kl:1:0 km:2:2 kn:4:2 ko:2:2 kok:4:D ks:1:0 ksb:1:0 ksh:b:0 ku:1:0 kw:E:F ky:1:2 lag:G:0 lb:1:0 lg:1:0 lij:7:H lkt:2:0 lld:f:z ln:3:0 lo:2:1 lt:I:2 lv:J:2 mas:1:0 mg:3:0 mgo:1:0 mk:K:L ml:1:2 mn:1:2 mr:1:D ms:2:1 mt:M:0 my:2:2 nah:1:0 naq:A:0 nb:1:2 nd:1:0 ne:1:N nl:7:2 nn:1:0 nnh:1:0 no:1:2 nqo:2:0 nr:1:0 nso:3:0 ny:1:0 nyn:1:0 om:1:0 or:1:O os:1:0 osa:2:0 pa:3:2 pap:1:0 pcm:4:0 pl:P:2 prg:J:2 ps:1:2 pt:Q:2 pt-PT:f:2 rm:1:0 ro:R:1 rof:1:0 ru:S:2 rwk:1:0 sah:2:0 saq:1:0 sat:A:0 sc:7:z scn:f:H sd:1:2 sdh:1:0 se:A:0 seh:1:0 ses:2:0 sg:2:0 shi:T:0 si:U:2 sk:i:2 sl:V:2 sma:A:0 smi:A:0 smj:A:0 smn:A:0 sms:A:0 sn:1:0 so:1:0 sq:1:W sr:e:2 ss:1:0 ssy:1:0 st:1:0 su:2:0 sv:7:X sw:7:2 syr:1:0 ta:1:2 te:1:2 teo:1:0 th:2:2 ti:3:0 tig:1:0 tk:1:Y tn:1:0 to:2:0 tpi:2:2 tr:1:2 ts:1:0 tzm:Z:0 ug:1:0 uk:S:- ur:7:2 uz:1:2 ve:1:0 vec:f:z vi:2:1 vo:1:0 vun:1:0 wa:3:0 wae:1:0 wo:2:0 xh:1:0 xog:1:0 yi:7:0 yo:2:0 yue:2:2 zh:2:2 zu:4:2";

const RULES: &str = r#"x
o:n=1|x:
x:
o:n=0..1|x:
o:i=0;n=1|x:
z:n=0|o:n=1|t:n=2|f:n%100=3..10|m:n%100=11..99|x:
o:n=1,5,7,8,9,10|t:n=2,3|f:n=4|m:n=6|x:
o:i=1&v=0|x:
o:i%10=1,2,5,7,8;i%100=20,50,70,80|f:i%10=3,4;i%1000=100,200,300,400,500,600,700,800,900|m:i=0;i%10=6;i%100=40,60,90|x:
o:n%10=1&n%100!11|f:n%10=2..4&n%100!12..14|m:n%10=0;n%10=5..9;n%100=11..14|x:
f:n%10=2,3&n%100!12,13|x:
z:n=0|o:n=1|x:
z:i=0|o:i=1|f:i=2,3,4,5,6|x:
o:n%10=1&n%100!11,71,91|t:n%10=2&n%100!12,72,92|f:n%10=3..4,9&n%100!10..19,70..79,90..99|m:n!0&n%1000000=0|x:
o:v=0&i%10=1&i%100!11;f%10=1&f%100!11|f:v=0&i%10=2..4&i%100!12..14;f%10=2..4&f%100!12..14|x:
o:i=1&v=0|m:e=0&i!0&i%1000000=0&v=0;e!0..5|x:
o:n=1,3|t:n=2|f:n=4|x:
o:v=0&i=1,2,3;v=0&i%10!4,6,9;v!0&f%10!4,6,9|x:
o:i=1&v=0|f:i=2..4&v=0|m:v!0|x:
z:n=0|o:n=1|t:n=2|f:n=3|m:n=6|x:
z:n=0,7,8,9|o:n=1|t:n=2|f:n=3,4|m:n=5,6|x:
o:n=1;t!0&i=0,1|x:
o:v=0&i%100=1;f%100=1|t:v=0&i%100=2;f%100=2|f:v=0&i%100=3..4;f%100=3..4|x:
o:n%10=1&n%100!11|t:n%10=2&n%100!12|f:n%10=3&n%100!13|x:
o:n=1|m:e=0&i!0&i%1000000=0&v=0;e!0..5|x:
o:i=0,1|x:
o:i=0,1|m:e=0&i!0&i%1000000=0&v=0;e!0..5|x:
o:n=1|t:n=2|f:n=3..6|m:n=7..10|x:
o:n=1,11|t:n=2,12|f:n=3..10,13..19|x:
o:n=1,11|t:n=2,12|f:n=3,13|x:
o:n=1|t:n=2,3|f:n=4|m:n=6|x:
o:v=0&i%10=1|t:v=0&i%10=2|f:v=0&i%100=0,20,40,60,80|m:v!0|x:
o:i=1&v=0;i=0&v!0|t:i=2&v=0|x:
o:n=1,5|x:
o:t=0&i%10=1&i%100!11;t%10=1&t%100!11|x:
m:n=11,8,80,800|x:
o:n=1|t:n=2|x:
o:i=1|m:i=0;i%100=2..20,40,60,80|x:
m:n%10=6;n%10=9;n%10=0&n!0|x:
o:n=1|t:n=2,3|f:n=4|x:
z:n=0|o:n=1|t:n%100=2,22,42,62,82;n%1000=0&n%100000=1000..20000,40000,60000,80000;n!0&n%1000000=100000|f:n%100=3,23,43,63,83|m:n!1&n%100=1,21,41,61,81|x:
o:n=1..4;n%100=1..4,21..24,41..44,61..64,81..84|m:n=5;n%100=5|x:
z:n=0|o:i=0,1&n!0|x:
m:n=11,8,80..89,800..899|x:
o:n%10=1&n%100!11..19|f:n%10=2..9&n%100!11..19|m:f!0|x:
z:n%10=0;n%100=11..19;v=2&f%100=11..19|o:n%10=1&n%100!11;v=2&f%10=1&f%100!11;v!2&f%10=1|x:
o:v=0&i%10=1&i%100!11;f%10=1&f%100!11|x:
o:i%10=1&i%100!11|t:i%10=2&i%100!12|m:i%10=7,8&i%100!17,18|x:
o:n=1|t:n=2|f:n=0;n%100=3..10|m:n%100=11..19|x:
o:n=1..4|x:
o:n=1,5,7..9|t:n=2,3|f:n=4|m:n=6|x:
o:i=1&v=0|f:v=0&i%10=2..4&i%100!12..14|m:v=0&i!1&i%10=0..1;v=0&i%10=5..9;v=0&i%100=12..14|x:
o:i=0..1|m:e=0&i!0&i%1000000=0&v=0;e!0..5|x:
o:i=1&v=0|f:v!0;n=0;n!1&n%100=1..19|x:
o:v=0&i%10=1&i%100!11|f:v=0&i%10=2..4&i%100!12..14|m:v=0&i%10=0;v=0&i%10=5..9;v=0&i%100=11..14|x:
o:i=0;n=1|f:n=2..10|x:
o:n=0,1;i=0&f=1|x:
o:v=0&i%100=1|t:v=0&i%100=2|f:v=0&i%100=3..4;v!0|x:
o:n=1|m:n%10=4&n%100!14|x:
o:n%10=1,2&n%100!11,12|x:
f:n%10=6,9;n=10|x:
o:n=0..1;n=11..99|x:
f:n%10=3&n%100!13|x:"#;

const RANGE_MAP: &str = "af:0 ak:1 am:2 an:0 ar:3 as:2 az:1 be:4 bg:0 bn:2 bs:5 ca:0 cs:6 cy:7 da:8 de:1 el:1 en:0 es:0 et:0 eu:0 fa:1 fi:0 fil:8 fr:2 ga:9 gl:1 gsw:1 gu:2 he:0 hi:2 hr:5 hu:1 hy:2 ia:0 id:0 io:0 is:8 it:1 ja:0 ka:a kk:1 km:0 kn:2 ko:0 ky:1 lij:1 lo:0 lt:4 lv:b mk:0 ml:1 mn:1 mr:2 ms:0 my:0 nb:0 ne:1 nl:1 no:0 or:1 pa:8 pcm:0 pl:6 ps:2 pt:2 ro:c ru:4 sc:1 scn:1 sd:1 si:2 sk:6 sl:d sq:1 sr:5 sv:0 sw:1 ta:1 te:1 th:0 tk:1 tr:1 ug:1 uk:4 ur:0 uz:1 vi:0 yue:0 zh:0 zu:2";

const RANGE_TABLES: &str = r#"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx
xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxoxxxx
xxxxxxxoxxxxxxxxxxxxxxxxxxxxxxxxxxxx
xzzfmxxxxfmxxxxfmxxxxfmxxxxfmxxxxfmx
xxxxxxxoxfmxxxxxxxxoxfmxxoxfmxxoxfmx
xxxxxxxoxfxxxxxxxxxoxfxxxxxxxxxoxfxx
xxxxxxxxxfmxxxxxxxxxxfmxxoxfmxxoxfmx
xotfmxxxtfmxxxxfmxxxxxmxxxxxxxxotfmx
xxxxxxxoxxxxxxxxxxxxxxxxxxxxxxxoxxxx
xxxxxxxxtfmxxxxfmxxxxfmxxxxxmxxotfmx
xxxxxxxxxxxoxxxxxxxxxxxxxxxxxxxxxxxx
xoxxxxxoxxxxxxxxxxxxxxxxxxxxxxxoxxxx
xxxxxxxxxfxxxxxxxxxfxfxxxxxxxxxxxfxx
xxxxxxxftfxxxftfxxxftfxxxxxxxxxftfxx"#;

/// What CLDR rules look at: the number, its integer digits, how many fraction digits it has, their
/// value with and without trailing zeros, and the exponent of compact and scientific notation.
const OPERANDS: [char; 6] = ['n', 'i', 'v', 'f', 't', 'e'];

/// The operands of one number, in the order of `OPERANDS`. Nothing equals `NONE`, which stands
/// for the number itself when it has a fraction, and for a negative exponent.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Operands([u64; 6]);

const NONE: u64 = u64::MAX;

impl Operands {
    pub(super) fn of_integer(value: u64, fraction_zeros: u32) -> Self {
        Self([value, value, u64::from(fraction_zeros), 0, 0, 0])
    }

    /// Takes the digits of a rounded number before and after the point, as ASCII text.
    /// Zeros in front of the number make no difference.
    #[optimize(size)]
    pub(super) fn of_digits(integer: &[u8], fraction: &[u8], exponent: i32) -> Self {
        let whole = value_of(integer);
        let used = fraction.iter().rposition(|&digit| digit != b'0');
        let trimmed = used.map_or(&[][..], |last| &fraction[..=last]);
        Self([
            if trimmed.is_empty() { whole } else { NONE },
            whole,
            fraction.len() as u64,
            value_of(fraction),
            value_of(trimmed),
            u64::try_from(exponent).unwrap_or(NONE),
        ])
    }
}

/// The value of any number of digits, as far as rules can tell. They look at the last six digits
/// at most, and compare whole values only with smaller ones.
#[optimize(size)]
fn value_of(digits: &[u8]) -> u64 {
    const PERIOD: u64 = 1_000_000;
    digits.iter().fold(0, |value, digit| {
        let value = value * 10 + u64::from(digit - b'0');
        if value < PERIOD * PERIOD {
            value
        } else {
            value % PERIOD + PERIOD * PERIOD / 10
        }
    })
}

/// One comparison such as `n%100=3..10,13` or `i!0`.
/// Without a modulus, that field is zero.
#[derive(Debug)]
struct Term {
    operand: usize,
    modulus: u64,
    negated: bool,
    ranges: Vec<(u32, u32)>,
}

impl Term {
    #[optimize(size)]
    fn parse(text: &str) -> Option<Self> {
        let at = text.find(['=', '!'])?;
        let (left, right) = text.split_at(at);
        let mut left = left.chars();
        let name = left.next()?;
        let modulus = left.as_str().strip_prefix('%').unwrap_or("0");
        let range = |part: &str| {
            let (low, high) = part.split_once("..").unwrap_or((part, part));
            Some((low.parse().ok()?, high.parse().ok()?))
        };
        Some(Self {
            operand: OPERANDS.iter().position(|&operand| operand == name)?,
            modulus: modulus.parse().ok()?,
            negated: right.starts_with('!'),
            ranges: right[1..].split(',').map(range).collect::<Option<_>>()?,
        })
    }

    #[optimize(size)]
    fn holds(&self, operands: &Operands) -> bool {
        let value = operands.0[self.operand];
        let compared = if self.modulus > 0 {
            value % self.modulus
        } else {
            value
        };
        let inside =
            |&(low, high): &(u32, u32)| u64::from(low) <= compared && compared <= u64::from(high);
        (value != NONE && self.ranges.iter().any(inside)) != self.negated
    }
}

/// A category with the conditions for it, of which one has to hold. Each is a list of terms that
/// must all hold. The last category has no conditions, as it takes all remaining numbers.
#[derive(Debug)]
struct Form {
    category: &'static str,
    conditions: Vec<Vec<Term>>,
}

/// The plural rules of one language, for either cardinal or ordinal numbers.
/// The first form that applies to a number decides.
#[derive(Debug)]
pub(in crate::builtins::intl) struct Rules(Vec<Form>);

impl Rules {
    pub(in crate::builtins::intl) fn new(language: &str, region: &str, ordinal: bool) -> Self {
        Self::numbered(ruleset(language, region, ordinal))
    }

    #[optimize(size)]
    fn numbered(ruleset: usize) -> Self {
        let text = RULES.split('\n').nth(ruleset).unwrap_or("x");
        let form = |form: &'static str| {
            let (code, conditions) = form.split_once(':').unwrap_or((form, ""));
            let conditions = conditions.split(';').filter(|text| !text.is_empty());
            Form {
                category: category_name(code.bytes().next().unwrap_or(b'x')),
                conditions: conditions
                    .map(|terms| terms.split('&').filter_map(Term::parse).collect())
                    .collect(),
            }
        };
        Self(text.split('|').map(form).collect())
    }

    pub(super) fn categories(&self) -> impl Iterator<Item = &'static str> {
        self.0.iter().map(|form| form.category)
    }

    #[optimize(size)]
    pub(super) fn select(&self, operands: &Operands) -> &'static str {
        let applies = |form: &&Form| {
            let mut conditions = form.conditions.iter();
            form.conditions.is_empty()
                || conditions.any(|terms| terms.iter().all(|term| term.holds(operands)))
        };
        self.0
            .iter()
            .find(applies)
            .map_or("other", |form| form.category)
    }
}

#[optimize(size)]
fn category_index(category: &str) -> usize {
    match category {
        "zero" => 0,
        "one" => 1,
        "two" => 2,
        "few" => 3,
        "many" => 4,
        _ => 5,
    }
}

/// The table of a language for `selectRange`. It has one letter for each pair of categories, of
/// which the first is the one of the start.
pub(super) fn range_table(language: &str) -> &'static [u8] {
    let id = tables::find(RANGE_MAP, ':', language).map_or(0, decode_id);
    RANGE_TABLES.split('\n').nth(id).unwrap_or("x").as_bytes()
}

pub(super) fn select_range(table: &[u8], start: &str, end: &str) -> &'static str {
    let index = category_index(start) * 6 + category_index(end);
    category_name(table.get(index).copied().unwrap_or(b'x'))
}

#[optimize(size)]
fn decode_id(text: &str) -> usize {
    text.bytes().fold(0, |value, byte| {
        let digit = match byte {
            b'0'..=b'9' => byte - b'0',
            b'a'..=b'z' => byte - b'a' + 10,
            b'A'..=b'Z' => byte - b'A' + 36,
            b'-' => 62,
            b'_' => 63,
            _ => 0,
        };
        value * 64 + usize::from(digit)
    })
}

/// The number of the line in `RULES` for a language.
/// English stands in for those that are not listed.
#[optimize(size)]
fn ruleset(language: &str, region: &str, ordinal: bool) -> usize {
    let name = match (language, region) {
        ("pt", "PT") => "pt-PT",
        _ => language,
    };
    let ids = tables::find(LOCALE_MAP, ':', name);
    let ids = ids.or_else(|| tables::find(LOCALE_MAP, ':', "en"));
    let (cardinal, other) = ids
        .and_then(|ids| ids.split_once(':'))
        .unwrap_or(("1", "2"));
    decode_id(if ordinal { other } else { cardinal })
}

#[optimize(size)]
fn category_name(code: u8) -> &'static str {
    match code {
        b'z' => "zero",
        b'o' => "one",
        b't' => "two",
        b'f' => "few",
        b'm' => "many",
        _ => "other",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn languages_can_be_searched() {
        tables::assert_searchable(LOCALE_MAP, ':');
        tables::assert_searchable(RANGE_MAP, ':');
        assert_eq!(ruleset("pt", "PT", false), decode_id("f"));
        assert_eq!(ruleset("pt", "BR", false), decode_id("Q"));
        assert_eq!(ruleset("uk", "", true), 62);
        assert_eq!(ruleset("qqq", "", true), ruleset("en", "", true));
        assert_eq!(range_table("qqq"), range_table("af"));
    }

    #[test]
    fn every_term_of_every_rule_is_understood() {
        for (number, text) in RULES.split('\n').enumerate() {
            let rules = Rules::numbered(number);
            let conditions = rules.0.iter().flat_map(|form| &form.conditions);
            let terms = conditions.map(Vec::len).sum::<usize>();
            assert_eq!(terms, text.matches(['=', '!']).count(), "{text}");
            assert_eq!(rules.categories().last(), Some("other"), "{text}");
        }
    }

    #[test]
    fn integers_match_their_digits() {
        let numbers = (0..1200).chain([99_999, 100_000, 999_999, 1_000_000, 1_000_001]);
        let numbers = numbers.chain([3_000_000, 1 << 40, 123_456_789_012_345]);
        let operands: Vec<_> = numbers
            .map(|number: u64| {
                let digits = number.to_string();
                let operands = Operands::of_digits(digits.as_bytes(), b"", 0);
                (Operands::of_integer(number, 0), operands)
            })
            .collect();
        for number in 0..RULES.split('\n').count() {
            let rules = Rules::numbered(number);
            for (integer, digits) in &operands {
                let expected = rules.select(digits);
                assert_eq!(rules.select(integer), expected, "{number} {integer:?}");
            }
        }
    }

    #[test]
    fn long_numbers_keep_what_rules_look_at() {
        let long = "9".repeat(300) + "000021";
        assert_eq!(value_of(long.as_bytes()) % 1_000_000, 21);
        assert!(value_of(long.as_bytes()) > 1_000_000);
        assert_eq!(value_of(b"999999999999"), 999_999_999_999);
        assert_eq!(value_of(b""), 0);
        let half = Operands::of_digits(b"0", b"50", -1);
        assert_eq!(half, Operands([NONE, 0, 2, 50, 5, NONE]));
        let whole = Operands::of_digits(b"007", b"00", 3);
        assert_eq!(whole, Operands([7, 7, 2, 0, 0, 3]));
        assert_eq!(Operands::of_integer(7, 2), Operands([7, 7, 2, 0, 0, 0]));
    }
}
