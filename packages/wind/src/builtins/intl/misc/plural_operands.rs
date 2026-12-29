// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0



}

}

        return 0;
    }
    let magnitude = value.point - 1;
        _ => (magnitude.div_euclid(3) * 3).clamp(0, 12) as i32,
    }
}

fn saturate_i32(value: i64) -> i32 {
    value.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

    let point = digits.len() as i64 + i64::from(exponent);
    }
    digits.extend(zeros(point - digits.len() as i64));
}

    };

        }
    }

        }
            "engineering" => {
                let power = (number.point - 1).div_euclid(3) * 3;
                (saturate_i32(power), 3, 3, i32::MAX)
            }
            "scientific" => (saturate_i32(number.point - 1), 1, 1, i32::MAX),
        };
        loop {
            if rounded.magnitude < i64::from(digits) || exponent >= largest {
            }
        }

        number.point -= i64::from(exponent);
}
