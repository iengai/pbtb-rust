//! `json.dumps(value, allow_nan=False)` text: Python's default separators,
//! ASCII escaping and float `repr`; object keys in the map's (sorted) order.
//!
//! Engine input written this way has the same number digits and the same
//! int/float spelling as the JSON passivbot sends, so the engine's own parser
//! (`serde_json`'s default, not correctly rounded, D8) reads the values
//! Python's engine reads. Key order differs from Python's insertion order; the
//! engine's deserialization does not depend on it.

use std::fmt::Write;

use anyhow::{bail, Result};
use serde_json::Value;

/// Python `repr(float)`: shortest round-trip digits, positional for
/// `1e-4 <= |x| < 1e16` (with `.0` when integral), else `d.ddde±XX`.
pub fn float_repr(x: f64) -> Result<String> {
    if !x.is_finite() {
        bail!("Out of range float values are not JSON compliant");
    }
    if x == 0.0 {
        return Ok(if x.is_sign_negative() { "-0.0" } else { "0.0" }.into());
    }
    let sci = format!("{x:e}");
    let (mantissa, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    let (sign, mantissa) = match mantissa.strip_prefix('-') {
        Some(m) => ("-", m),
        None => ("", mantissa),
    };
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    // Decimal point position relative to the digit string (Python's decpt).
    let decpt = exp + 1;
    if (-3..=16).contains(&decpt) {
        let n = digits.len() as i32;
        let body = if decpt <= 0 {
            format!("0.{}{}", "0".repeat((-decpt) as usize), digits)
        } else if decpt >= n {
            format!("{}{}.0", digits, "0".repeat((decpt - n) as usize))
        } else {
            let (a, b) = digits.split_at(decpt as usize);
            format!("{a}.{b}")
        };
        Ok(format!("{sign}{body}"))
    } else {
        let (first, rest) = digits.split_at(1);
        let mant = if rest.is_empty() {
            first.to_string()
        } else {
            format!("{first}.{rest}")
        };
        let e = decpt - 1;
        Ok(format!(
            "{sign}{mant}e{}{:02}",
            if e < 0 { '-' } else { '+' },
            e.abs()
        ))
    }
}

fn write_str(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 || (c as u32) > 0x7e => {
                let mut buf = [0u16; 2];
                for unit in c.encode_utf16(&mut buf) {
                    let _ = write!(out, "\\u{unit:04x}");
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn write_value(out: &mut String, v: &Value) -> Result<()> {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => {
            if n.is_i64() || n.is_u64() {
                out.push_str(&n.to_string());
            } else {
                out.push_str(&float_repr(n.as_f64().unwrap_or(f64::NAN))?);
            }
        }
        Value::String(s) => write_str(out, s),
        Value::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_value(out, x)?;
            }
            out.push(']');
        }
        Value::Object(o) => {
            out.push('{');
            for (i, (k, x)) in o.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_str(out, k);
                out.push_str(": ");
                write_value(out, x)?;
            }
            out.push('}');
        }
    }
    Ok(())
}

/// `json.dumps(value, allow_nan=False)` with keys in the map's order.
pub fn dumps(v: &Value) -> Result<String> {
    let mut out = String::new();
    write_value(&mut out, v)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn repr_matches_python() {
        let cases = [
            (1e-05, "1e-05"),
            (1.5e-05, "1.5e-05"),
            (0.0001, "0.0001"),
            (0.00012345, "0.00012345"),
            (10000.0, "10000.0"),
            (1e16, "1e+16"),
            (1.2345e16, "1.2345e+16"),
            (9999999999999998.0, "9999999999999998.0"),
            (0.655656, "0.655656"),
            (-2.5, "-2.5"),
            (123456789.125, "123456789.125"),
            (1e22, "1e+22"),
            (5e-324, "5e-324"),
            (0.1 + 0.2, "0.30000000000000004"),
        ];
        for (x, want) in cases {
            assert_eq!(float_repr(x).unwrap(), want, "{x}");
        }
        assert!(float_repr(f64::NAN).is_err());
    }

    #[test]
    fn dumps_matches_python() {
        let v = json!({"a": [1, 2.0, null, true], "b": "x\u{e9}\"", "c": {"d": -1}});
        let want = concat!(
            r#"{"a": [1, 2.0, null, true], "b": "x"#,
            "\\u00e9",
            r#"\"", "c": {"d": -1}}"#
        );
        assert_eq!(dumps(&v).unwrap(), want);
    }
}
