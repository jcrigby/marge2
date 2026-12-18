//! Number parsing and formatting that match the oracle's, digit for digit.
//!
//! Sensor readings arrive as text. Whether a reading counts as a number, and
//! how a converted value is written back out, follow Python's rules because
//! that is what the oracle runs on.

/// The zero of every run of ten decimal digits in Unicode 16 (the oracle's
/// Python): each run is the zero and the nine code points after it. Taken
/// from `unicodedata` on the pinned release.
const DECIMAL_ZEROS: [u32; 76] = [
    0x30, 0x660, 0x6f0, 0x7c0, 0x966, 0x9e6, 0xa66, 0xae6, 0xb66, 0xbe6,
    0xc66, 0xce6, 0xd66, 0xde6, 0xe50, 0xed0, 0xf20, 0x1040, 0x1090, 0x17e0,
    0x1810, 0x1946, 0x19d0, 0x1a80, 0x1a90, 0x1b50, 0x1bb0, 0x1c40, 0x1c50, 0xa620,
    0xa8d0, 0xa900, 0xa9d0, 0xa9f0, 0xaa50, 0xabf0, 0xff10, 0x104a0, 0x10d30, 0x10d40,
    0x11066, 0x110f0, 0x11136, 0x111d0, 0x112f0, 0x11450, 0x114d0, 0x11650, 0x116c0, 0x116d0,
    0x116da, 0x11730, 0x118e0, 0x11950, 0x11bf0, 0x11c50, 0x11d50, 0x11da0, 0x11f50, 0x16130,
    0x16a60, 0x16ac0, 0x16b50, 0x16d70, 0x1ccf0, 0x1d7ce, 0x1d7d8, 0x1d7e2, 0x1d7ec, 0x1d7f6,
    0x1e140, 0x1e2f0, 0x1e4f0, 0x1e5f1, 0x1e950, 0x1fbf0,
];

/// Whether `c` is a Unicode decimal digit, as Python's `str.isdecimal()`.
pub fn py_is_decimal(c: char) -> bool {
    let n = c as u32;
    DECIMAL_ZEROS.iter().rev().find(|z| **z <= n).is_some_and(|z| n - z < 10)
}

/// Python's `str.isspace()`, which `str.strip()` uses.
pub fn py_is_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

/// What Python does to number text before reading it: every Unicode
/// decimal digit becomes its ASCII digit and every non-ASCII space a plain
/// space. ASCII is kept as it is, so `\x1c`, a space to `str.strip()`, is
/// not one here. Other characters are kept, so the text fails to parse.
pub fn py_ascii_number(text: &str) -> std::borrow::Cow<'_, str> {
    if text.is_ascii() {
        return text.into();
    }
    text.chars()
        .map(|c| {
            if !c.is_ascii() && c.is_whitespace() {
                return ' ';
            }
            let n = c as u32;
            match DECIMAL_ZEROS.iter().rev().find(|z| **z <= n) {
                Some(z) if n - z < 10 => char::from(b'0' + (n - z) as u8),
                _ => c,
            }
        })
        .collect::<String>()
        .into()
}

/// Python's `int(text)`: surrounding whitespace, a sign, then decimal
/// digits (any Unicode decimal digits) with single underscores between
/// them. None where Python raises. Python's integers have no limit; here
/// they saturate at the ends of `i128`.
pub fn py_int_text(text: &str) -> Option<i128> {
    let ascii = py_ascii_number(text);
    let t = ascii.trim();
    let d = t.strip_prefix(['+', '-']).unwrap_or(t);
    let ok = !d.is_empty()
        && !d.starts_with('_')
        && !d.ends_with('_')
        && !d.contains("__")
        && d.bytes().all(|b| b.is_ascii_digit() || b == b'_');
    if !ok {
        return None;
    }
    let n: i128 = d.replace('_', "").parse().unwrap_or(i128::MAX);
    Some(if t.starts_with('-') { -n } else { n })
}

/// Python's `int(v)` of a JSON value: text as [`py_int_text`], a float
/// truncated, a boolean as 0 or 1. None where Python raises.
pub fn py_int_json(v: &serde_json::Value) -> Option<i128> {
    use serde_json::Value;
    match v {
        Value::Bool(b) => Some(*b as i128),
        Value::Number(n) => n.as_i64().map(i128::from).or_else(|| n.as_u64().map(i128::from)).or_else(|| {
            n.as_f64().filter(|f| f.is_finite()).map(|f| f.trunc() as i128)
        }),
        Value::String(s) => py_int_text(s),
        _ => None,
    }
}

/// Python's `float(v)` of a JSON value. None where Python raises.
pub fn py_float_json(v: &serde_json::Value) -> Option<f64> {
    use serde_json::Value;
    match v {
        Value::Bool(b) => Some(*b as i64 as f64),
        Value::Number(n) => n.as_f64(),
        Value::String(s) => py_float(s),
        _ => None,
    }
}

/// Parse like Python's `float()`: surrounding whitespace, a sign, digits with
/// single underscores between them, an optional fraction and exponent, or
/// one of `inf`, `infinity`, `nan` in any case. Digits may be any Unicode
/// decimal digits.
pub fn py_float(text: &str) -> Option<f64> {
    let ascii = py_ascii_number(text);
    let s = ascii.trim();
    let body = s.strip_prefix(['+', '-']).unwrap_or(s);
    let lower = body.to_ascii_lowercase();
    if matches!(lower.as_str(), "inf" | "infinity" | "nan") {
        return s.replace('_', "").parse().ok();
    }
    // digits := digit ("_"? digit)*
    fn digits(b: &[u8], mut i: usize) -> Option<usize> {
        if !b.get(i)?.is_ascii_digit() {
            return None;
        }
        i += 1;
        loop {
            match (b.get(i), b.get(i + 1)) {
                (Some(d), _) if d.is_ascii_digit() => i += 1,
                (Some(b'_'), Some(d)) if d.is_ascii_digit() => i += 2,
                _ => return Some(i),
            }
        }
    }
    let b = body.as_bytes();
    let mut i = 0;
    let int_part = digits(b, i);
    if let Some(end) = int_part {
        i = end;
    }
    if b.get(i) == Some(&b'.') {
        i += 1;
        match digits(b, i) {
            Some(end) => i = end,
            None if int_part.is_none() => return None,
            None => {}
        }
    } else if int_part.is_none() {
        return None;
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(b.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        i = digits(b, i)?;
    }
    if i != b.len() {
        return None;
    }
    s.replace('_', "").parse().ok()
}

/// Format like Python's `format(x, ".15")`: fifteen significant digits,
/// trailing zeros dropped, at least one digit after the point in plain
/// notation, and scientific notation for exponents below -4 or above 13.
pub fn py_format_15(x: f64) -> String {
    if !x.is_finite() {
        return if x.is_nan() { "nan".into() } else if x > 0.0 { "inf".into() } else { "-inf".into() };
    }
    let sci = format!("{:.14e}", x.abs());
    let (mantissa, exp) = sci.split_once('e').expect("exponent form always has an e");
    let exp: i32 = exp.parse().expect("exponent is an integer");
    let all: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    let digits = all.trim_end_matches('0');
    let digits = if digits.is_empty() { "0" } else { digits };
    let sign = if x.is_sign_negative() { "-" } else { "" };
    if !(-4..14).contains(&exp) {
        let (head, tail) = digits.split_at(1);
        let point = if tail.is_empty() { "" } else { "." };
        let esign = if exp < 0 { '-' } else { '+' };
        return format!("{sign}{head}{point}{tail}e{esign}{:02}", exp.abs());
    }
    if exp < 0 {
        return format!("{sign}0.{}{digits}", "0".repeat((-exp - 1) as usize));
    }
    let int_len = exp as usize + 1;
    if digits.len() <= int_len {
        format!("{sign}{digits}{}.0", "0".repeat(int_len - digits.len()))
    } else {
        format!("{sign}{}.{}", &digits[..int_len], &digits[int_len..])
    }
}

/// Format like Python's `repr(x)`: the shortest digits that read back as the
/// same float, always with a fraction in plain notation, and scientific
/// notation for exponents below -4 or above 15.
pub fn py_repr_float(x: f64) -> String {
    if !x.is_finite() {
        return if x.is_nan() { "nan".into() } else if x > 0.0 { "inf".into() } else { "-inf".into() };
    }
    let sci = format!("{:e}", x.abs());
    let (mantissa, exp) = sci.split_once('e').expect("exponent form always has an e");
    let exp: i32 = exp.parse().expect("exponent is an integer");
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    let sign = if x.is_sign_negative() { "-" } else { "" };
    if !(-4..16).contains(&exp) {
        let (head, tail) = digits.split_at(1);
        let point = if tail.is_empty() { "" } else { "." };
        let esign = if exp < 0 { '-' } else { '+' };
        return format!("{sign}{head}{point}{tail}e{esign}{:02}", exp.abs());
    }
    if exp < 0 {
        return format!("{sign}0.{}{digits}", "0".repeat((-exp - 1) as usize));
    }
    let int_len = exp as usize + 1;
    if digits.len() <= int_len {
        format!("{sign}{digits}{}.0", "0".repeat(int_len - digits.len()))
    } else {
        format!("{sign}{}.{}", &digits[..int_len], &digits[int_len..])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn parses_what_python_parses() {
        for (text, want) in [("40", 40.0), (" 50 ", 50.0), ("+5", 5.0), ("1_000", 1000.0), ("5.", 5.0), (".5", 0.5),
                             ("1e2", 100.0), ("1E2", 100.0), ("-0", 0.0), ("1_0.5_0e1_0", 10.5e10), ("21.50", 21.5)] {
            assert_eq!(py_float(text), Some(want), "{text:?}");
        }
        for text in ["", " ", "abc", "0x10", "1__0", "_1", "1_", ".", "e5", "1e", "1e+", "5 5", "--5", "1.2.3", "1_.5"] {
            assert_eq!(py_float(text), None, "{text:?}");
        }
        assert!(py_float("nan").unwrap().is_nan());
        assert!(py_float("Infinity").unwrap().is_infinite());
        assert!(py_float("-inf").unwrap().is_infinite());
        assert!(py_float("1e400").unwrap().is_infinite());
    }

    /// Expected strings produced by CPython 3.14 `format(x, ".15")`.
    #[test]
    fn formats_like_python() {
        for (x, want) in [
            (1e14, "1e+14"), (1e15, "1e+15"), (1e16, "1e+16"), (123456789012345.0, "1.23456789012345e+14"),
            (1234567890123456.0, "1.23456789012346e+15"), (0.0001, "0.0001"), (0.00001, "1e-05"), (-0.0, "-0.0"),
            (5.55555555555556e19, "5.55555555555556e+19"), (100.0, "100.0"), (0.1 + 0.2, "0.3"),
            (1.0 / 3.0, "0.333333333333333"), (2.5e-5, "2.5e-05"), (999999999999999.9, "1e+15"),
            (99999999999999.98, "1e+14"), (34.0 / 1.8, "18.8888888888889"), ((19.1 - 32.0) / 1.8, "-7.16666666666667"),
            (0.0, "0.0"), (-40.0, "-40.0"), (16.09344, "16.09344"), (68587087.29055555, "68587087.2905556"),
        ] {
            assert_eq!(py_format_15(x), want, "{x:?}");
        }
    }

    /// Expected strings produced by CPython 3.14 `repr(x)`; the first rows
    /// were also seen as sensor states on the oracle.
    #[test]
    fn reprs_like_python() {
        for (x, want) in [
            (1.0, "1.0"), (1e21, "1e+21"), (1e16, "1e+16"), (123456789012345.6, "123456789012345.6"),
            (0.00001, "1e-05"), (0.0001, "0.0001"), (-0.5, "-0.5"), (0.1, "0.1"), (1e15, "1000000000000000.0"),
            (0.1 + 0.2, "0.30000000000000004"), (1.5e-7, "1.5e-07"), (-0.0, "-0.0"), (2.5, "2.5"),
            (1.2345678901234567e17, "1.2345678901234566e+17"), (48.62, "48.62"), (1e100, "1e+100"),
        ] {
            assert_eq!(py_repr_float(x), want, "{x:?}");
        }
    }

    proptest! {
        /// `repr` never loses anything: the text reads back as the same float.
        #[test]
        fn repr_round_trips(x in proptest::num::f64::NORMAL | proptest::num::f64::ZERO | proptest::num::f64::SUBNORMAL) {
            prop_assert_eq!(py_float(&py_repr_float(x)).map(f64::to_bits), Some(x.to_bits()));
        }

        /// Formatting loses at most the sixteenth significant digit, and the
        /// result is itself something the parser accepts.
        #[test]
        fn format_round_trips(x in proptest::num::f64::NORMAL | proptest::num::f64::ZERO) {
            let back = py_float(&py_format_15(x)).unwrap();
            prop_assert!((back - x).abs() <= x.abs() * 1e-14, "{} -> {} -> {}", x, py_format_15(x), back);
        }

        /// Anything Rust prints for a float, the Python-style parser reads back exactly.
        #[test]
        fn parses_rust_output(x in proptest::num::f64::NORMAL) {
            prop_assert_eq!(py_float(&format!("{x:e}")), Some(x));
            prop_assert_eq!(py_float(&format!("  {x}  ")), Some(x));
        }
    }
}
