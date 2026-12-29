/// The two digits of every number below 100, for decimal output that writes two at a time.
pub(crate) const DIGIT_PAIRS: &[u8; 200] = b"00010203040506070809101112131415161718192021222324252627282930313233343536373839404142434445464748495051525354555657585960616263646566676869707172737475767778798081828384858687888990919293949596979899";

    if radix == 10 {
        // Two digits per division, and a division by a constant is only a multiplication.
        while rest >= 100 {
            let pair = (rest % 100) as usize * 2;
            rest /= 100;
            start -= 2;
            buffer[start] = DIGIT_PAIRS[pair];
            buffer[start + 1] = DIGIT_PAIRS[pair + 1];
        }
        if rest >= 10 {
            let pair = rest as usize * 2;
            start -= 2;
            buffer[start] = DIGIT_PAIRS[pair];
            buffer[start + 1] = DIGIT_PAIRS[pair + 1];
        } else {
            start -= 1;
            buffer[start] = b'0' + rest as u8;
        }
    } else {
        loop {
            start -= 1;
            buffer[start] = digit_char((rest % radix) as u8);
            rest /= radix;
            if rest == 0 {
                break;
            }
    use super::super::number_to_string;
    #[cfg(feature = "local-number-formatters")]
    use super::super::to_fixed;
    #[cfg(feature = "local-number-formatters")]
    #[cfg(feature = "local-number-formatters")]
                let expected = if radix == 10 {
                    value.to_string()
                } else {
                    number_to_string(f64::from(value), radix)
                };

    #[test]
    fn int_digits_decimal_matches_i32_text() {
        let mut values: Vec<i32> = (-1000..=1000).collect();
        values.extend([9, 10, 99, 100, 999, 1000, 9999, 10_000, i32::MAX, i32::MIN]);
        values.extend([-9, -10, -99, -100, -999, -1000, -9999, -10_000]);
        for value in values {
            let mut buffer = [0; INT_DIGITS];
            let text = int_digits(value, 10, &mut buffer);
            assert_eq!(text, value.to_string().as_bytes(), "{value}");
        }
        assert_eq!(number_to_string(0.0, 10), "0");
        assert_eq!(number_to_string(-0.0, 10), "0");
    }
