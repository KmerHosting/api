//! JavaScript value semantics the TypeScript gateway relied on implicitly.
//!
//! The Bun service parsed every JSON document into JavaScript values and wrote them back with
//! `JSON.stringify`. To keep the wire format byte-for-byte identical, outgoing JSON goes through
//! [`stringify`], which reproduces `JSON.stringify`: numbers are printed the way JavaScript prints
//! them (`6000000.0` becomes `6000000`, `1e21` becomes `1e+21`) and object keys that are array
//! indices come first in ascending order, as in every JavaScript engine. [`string`] is `String(value)`
//! and [`truthy`] is JavaScript truthiness.

use serde_json::Value;

/// `JSON.stringify(value)` for a parsed JSON value.
pub fn stringify(value: &Value) -> String {
    let mut out = String::new();
    write(value, &mut out);
    out
}

fn write(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => match n.as_f64() {
            Some(f) if f.is_finite() => out.push_str(&number(f)),
            _ => out.push_str("null"),
        },
        Value::String(s) => out.push_str(&serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            for (i, key) in ordered_keys(map).into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(key).unwrap_or_else(|_| "\"\"".into()));
                out.push(':');
                write(&map[key], out);
            }
            out.push('}');
        }
    }
}

/// An array index as JavaScript defines it: the canonical decimal form of an integer below 2^32 - 1.
fn array_index(key: &str) -> Option<u32> {
    if key.is_empty() || key.len() > 10 || (key.len() > 1 && key.starts_with('0')) || !key.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    key.parse::<u64>().ok().filter(|n| *n < u32::MAX as u64).map(|n| n as u32)
}

/// Own property order of a JavaScript object: array indices ascending, then the other keys in insertion order.
fn ordered_keys(map: &serde_json::Map<String, Value>) -> Vec<&String> {
    let mut indices: Vec<(u32, &String)> = map.keys().filter_map(|k| array_index(k).map(|n| (n, k))).collect();
    indices.sort_by_key(|(n, _)| *n);
    let mut keys: Vec<&String> = indices.into_iter().map(|(_, k)| k).collect();
    keys.extend(map.keys().filter(|k| array_index(k).is_none()));
    keys
}

/// `Number.prototype.toString()` for a finite number (ECMAScript Number::toString, radix 10).
pub fn number(f: f64) -> String {
    if f == 0.0 {
        return "0".into();
    }
    if !f.is_finite() {
        return if f.is_nan() {
            "NaN".into()
        } else if f > 0.0 {
            "Infinity".into()
        } else {
            "-Infinity".into()
        };
    }
    // Rust's `{:e}` prints the shortest digits that round-trip, as JavaScript does.
    let formatted = format!("{:e}", f.abs());
    let (mantissa, exponent) = formatted.split_once('e').unwrap_or((&formatted, "0"));
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let k = digits.len() as i32;
    let n = exponent + 1;
    let body = if k <= n && n <= 21 {
        format!("{digits}{}", "0".repeat((n - k) as usize))
    } else if 0 < n && n <= 21 {
        format!("{}.{}", &digits[..n as usize], &digits[n as usize..])
    } else if -6 < n && n <= 0 {
        format!("0.{}{digits}", "0".repeat((-n) as usize))
    } else {
        let e = n - 1;
        let sign = if e >= 0 { "+" } else { "-" };
        if k == 1 {
            format!("{digits}e{sign}{}", e.abs())
        } else {
            format!("{}.{}e{sign}{}", &digits[..1], &digits[1..], e.abs())
        }
    };
    if f < 0.0 { format!("-{body}") } else { body }
}

/// `String(value)` (and `${value}` in a template literal) for a parsed JSON value.
pub fn string(value: &Value) -> String {
    match value {
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => number(n.as_f64().unwrap_or(f64::NAN)),
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| if item.is_null() { String::new() } else { string(item) })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".into(),
    }
}

/// `${value}` for a property that may be missing (`undefined`).
pub fn template(value: Option<&Value>) -> String {
    value.map(string).unwrap_or_else(|| "undefined".into())
}

/// JavaScript truthiness of a value that may be missing (`undefined`).
pub fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(_)) | Some(Value::Object(_)) => true,
    }
}

/// `value[0]` when `value` is an array (`undefined` otherwise).
pub fn first(value: &Value) -> Option<&Value> {
    value.as_array().and_then(|rows| rows.first())
}

/// `string.slice(0, max)`: at most `max` UTF-16 code units (never splitting a character).
pub fn slice_utf16(s: &str, max: usize) -> String {
    let mut units = 0;
    s.chars()
        .take_while(|c| {
            units += c.len_utf16();
            units <= max
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn prints_numbers_like_javascript() {
        let cases = [
            (0.0, "0"),
            (-0.0, "0"),
            (1.0, "1"),
            (6_000_000.0, "6000000"),
            (12.5, "12.5"),
            (-1.25, "-1.25"),
            (0.1 + 0.2, "0.30000000000000004"),
            (1e21, "1e+21"),
            (1.5e21, "1.5e+21"),
            (1e20, "100000000000000000000"),
            (1e300, "1e+300"),
            (0.000001, "0.000001"),
            (0.0000001, "1e-7"),
            (1.5e-7, "1.5e-7"),
            (123456789.125, "123456789.125"),
            (9007199254740993.0, "9007199254740992"),
        ];
        for (input, expected) in cases {
            assert_eq!(number(input), expected, "{input}");
        }
    }

    #[test]
    fn stringifies_like_json_stringify() {
        let value: Value = serde_json::from_str(r#"{"b":1.0,"10":true,"a":[null,"x\u0001\n"],"2":{"z":6000000.0},"01":0}"#).unwrap();
        assert_eq!(
            stringify(&value),
            r#"{"2":{"z":6000000},"10":true,"b":1,"a":[null,"x\u0001\n"],"01":0}"#
        );
        assert_eq!(stringify(&json!("é/\u{2028}")), "\"é/\u{2028}\"");
    }

    #[test]
    fn converts_like_string_and_truthiness() {
        assert_eq!(string(&json!([1, null, "a"])), "1,,a");
        assert_eq!(string(&json!({ "a": 1 })), "[object Object]");
        assert_eq!(template(None), "undefined");
        assert!(!truthy(Some(&json!(""))) && !truthy(Some(&json!(0))) && !truthy(None) && truthy(Some(&json!([]))));
    }

    #[test]
    fn slices_utf16_units() {
        assert_eq!(slice_utf16("abc", 2), "ab");
        assert_eq!(slice_utf16("a😀b", 2), "a");
        assert_eq!(slice_utf16("a😀b", 3), "a😀");
    }
}
