// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0


use super::decimal::{Decimal, Limits, Rounded, decimal_to_f64, icu_exponent_error, parse_decimal_text};
use crate::builtins::{R, err, to_num, to_text};
use crate::error::ErrorKind;
use crate::host::HostHooks;
use crate::value::Value;
use crate::vm::Vm;

        "de" => !matches!(region, "CH" | "LI"),
        "fr" => region != "CH",
        "es" => matches!(region, "" | "ES" | "IC" | "EA" | "GQ" | "CA"),
        "ca" | "gl" => matches!(region, "" | "ES"),
        "lt" | "cs" | "sk" | "ro" | "ru" | "hr" | "sl" | "mk" | "sv" | "da" | "fi" | "nb"
        | "nn" | "no" => true,
        _ => false,
    }
}

pub(super) enum Special {
    Nan,
    Inf,
}
pub(super) struct ParsedValue {
    negative: bool,
    pub(super) special: Option<Special>,
    dec: Decimal,
    pub(super) approx: f64,
}

            negative,
            special: None,
            dec,
    }
    pub(super) fn of_text(text: &str) -> R<Option<Self>> {
            return Ok(Some(Self::of(f64::NAN)));
        }
        };
        if body == "Infinity" {
            return Ok(Some(Self::of(if negative { -infinity } else { infinity })));
        }
        let Some(dec) = parse_decimal_text(body) else {
            return Ok(None);
        };
        if icu_exponent_error(&dec, body) {
            return Err(err(ErrorKind::TypeError, "Internal error. Icu error."));
        }
        if decimal_to_f64(&dec).is_infinite() {
            let infinity = if negative {
                f64::NEG_INFINITY
            } else {
                f64::INFINITY
            };
            return Ok(Some(Self::of(infinity)));
        }
        Ok(Some(Self::of_decimal(negative, dec)))
    }
}

    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
        let text = crate::builtins::bigint_ops::bigint_to_string(vm, id, 10)?;
        let dec = parse_decimal_text(&text).unwrap_or_else(Decimal::zero);
    if value.is_string() {
        let text = to_text(vm, host, value)?;
        if let Some(parsed) = ParsedValue::of_text(&text)? {
            return Ok(parsed);
        }
}

        };
        }
        } else {
            }
        }
    }
        }
    }
    fn compact_scale(&self, size: f64, original: f64, magnitude: i64) -> Option<Scale> {
        let thousands =
            |least: i32| (magnitude.div_euclid(3) * 3).clamp(i64::from(least), 12) as i32;
                    3 => "Tausend",
                    6 => "Millionen",
                    9 => "Milliarden",
                    _ => "Billionen",
                };
            }
                } else {
                }
            }
        }
    }
    fn exponent_of(&self, number: &Decimal) -> i64 {
        if number.is_zero() {
            return 0;
        }
            "engineering" => (number.point - 1).div_euclid(3) * 3,
            _ => number.point - 1,
    }
        }
            }
        }
            }
        }
    }
                    scale = self.compact_scale(size, value.approx.abs(), number.point - 1);
                    number.point -= i64::from(scale.exponent);
                limits = limits.with_fraction(compact_max_frac(&number));
            }
                let power = self.exponent_of(&number);
            }
        }
        } else {
        }
            }
            let magnitude = exponent.unsigned_abs();
            if let Ok(small) = i32::try_from(magnitude) {
                out.push_number("exponentInteger", i64::from(small), 1, &None);
            } else {
                let text = magnitude.to_string();
                out.push_ascii("exponentInteger", text.as_bytes(), &None);
            }
        }
            }
        }
        }
    }
}
fn compact_max_frac(number: &Decimal) -> u32 {
    if number.is_zero() {
        return 0;
    }
    (2 - number.point).clamp(0, 100) as u32
}
    };
}

fn unit_display_text(config: &Config, one: bool) -> (String, bool) {
    let plural = |name: &str| -> String {
        if one {
            return name.to_owned();
        }
        match name {
            "kilometer" => "kilometers",
            "meter" => "meters",
            "hour" => "hours",
            "second" => "seconds",
            "minute" => "minutes",
            "day" => "days",
            "percent" => "percent",
            "year" => "years",
            "month" => "months",
            "week" => "weeks",
            "millisecond" => "milliseconds",
            "microsecond" => "microseconds",
            "nanosecond" => "nanoseconds",
            "gram" => "grams",
            "kilogram" => "kilograms",
            "liter" => "liters",
            "mile" => "miles",
            "foot" => "feet",
            "inch" => "inches",
            "yard" => "yards",
            "pound" => "pounds",
            "ounce" => "ounces",
            other => other,
        }
        .to_owned()
    };
    let short_standalone = |unit: &str| -> String {
        match unit {
            "kilometer" => "km",
            "meter" => "m",
            "hour" => "hr",
            "second" => "sec",
            "minute" => "min",
            "day" => {
                if one {
                    "day"
                } else {
                    "days"
                }
            }
            "week" => "wk",
            "month" => "mo",
            "year" => "yr",
            "percent" => "%",
            "liter" => "L",
            "gram" => "g",
            "kilogram" => "kg",
            "celsius" => "°C",
            "fahrenheit" => "°F",
            "mile" => "mi",
            "foot" => "ft",
            "inch" => "in",
            "yard" => "yd",
            "pound" => "lb",
            "ounce" => "oz",
            other => other,
        }
        .to_owned()
    };
    let short_compound = |unit: &str| -> String {
        match unit {
            "kilometer" => "km",
            "meter" => "m",
            "hour" => "h",
            "second" => "s",
            "minute" => "min",
            "day" => "day",
            "week" => "wk",
            "month" => "mo",
            "year" => "yr",
            "percent" => "%",
            "liter" => "L",
            "gram" => "g",
            "kilogram" => "kg",
            "celsius" => "°C",
            "fahrenheit" => "°F",
            "mile" => "mi",
            "foot" => "ft",
            "inch" => "in",
            "yard" => "yd",
            "pound" => "lb",
            "ounce" => "oz",
            other => other,
        }
        .to_owned()
    };
    let unit = config.unit.as_str();
    let text = if let Some((left, right)) = unit.split_once("-per-") {
            "long" => format!("{} per {}", plural(left), right),
            _ => format!("{}/{}", short_compound(left), short_compound(right)),
        }
    } else {
            "long" => plural(unit),
            _ => short_standalone(unit),
        }
    };
    (text, config.unit_display != "narrow" && unit != "percent")
}

// DurationFormat access to NumberFormat parts.

}

    let config = Config {
        style: if spec.unit.is_some() {
            "unit"
        } else {
            "decimal"
        unit: spec.unit.unwrap_or("").to_owned(),
    };
}
