//! JSON with JavaScript's view of it: numbers are doubles, an object keeps the
//! first position and the last value of a repeated key.
//!
//! Control frames and signaling messages are read by the web client with
//! `JSON.parse` and then inspected field by field. Reading them the same way
//! here (strict RFC 8259 grammar, then explicit checks) keeps the clients
//! agreeing on which messages are valid. A lone UTF-16 surrogate, which
//! JavaScript keeps in a string, becomes U+FFFD: a Rust string cannot hold one,
//! and the page writes U+FFFD in its place wherever it encodes the string.

use std::collections::HashMap;
use std::fmt::Write as _;

/// The largest integer a double holds exactly (`Number.MAX_SAFE_INTEGER`).
pub const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// Nesting deeper than this is refused.
pub const MAX_DEPTH: usize = 64;

#[derive(Clone, PartialEq)]
pub enum JsonValue {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<JsonValue>),
    Obj(JsonObject),
}

/// An object in field order, without repeated keys.
#[derive(Clone, PartialEq, Default)]
pub struct JsonObject {
    fields: Vec<(String, JsonValue)>,
}

// Parsed JSON carries file names, SDP and chat text: only its shape.
impl std::fmt::Debug for JsonValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            JsonValue::Null => f.write_str("Null"),
            JsonValue::Bool(_) => f.write_str("Bool(***)"),
            JsonValue::Num(_) => f.write_str("Num(***)"),
            JsonValue::Str(s) => write!(f, "Str({} bytes)", s.len()),
            JsonValue::Arr(a) => write!(f, "Arr({} items)", a.len()),
            JsonValue::Obj(o) => o.fmt(f),
        }
    }
}

impl std::fmt::Debug for JsonObject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Obj({} fields)", self.fields.len())
    }
}

impl JsonObject {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, key: &str) -> Option<&JsonValue> {
        self.fields.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    /// Sets `key`: a new key goes last, an existing one keeps its position.
    pub fn insert(&mut self, key: impl Into<String>, value: JsonValue) {
        let key = key.into();
        match self.fields.iter_mut().find(|(k, _)| *k == key) {
            Some((_, v)) => *v = value,
            None => self.fields.push((key, value)),
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &JsonValue)> {
        self.fields.iter().map(|(k, v)| (k.as_str(), v))
    }

    pub fn len(&self) -> usize {
        self.fields.len()
    }

    pub fn is_empty(&self) -> bool {
        self.fields.is_empty()
    }
}

impl JsonValue {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            JsonValue::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_obj(&self) -> Option<&JsonObject> {
        match self {
            JsonValue::Obj(o) => Some(o),
            _ => None,
        }
    }

    pub fn as_arr(&self) -> Option<&[JsonValue]> {
        match self {
            JsonValue::Arr(a) => Some(a),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            JsonValue::Num(n) => Some(*n),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            JsonValue::Bool(b) => Some(*b),
            _ => None,
        }
    }

    /// The number as an integer, if it is one JavaScript calls a safe integer.
    pub fn as_safe_integer(&self) -> Option<i64> {
        let d = self.as_f64()?;
        if !d.is_finite() || d.fract() != 0.0 || d.abs() > MAX_SAFE_INTEGER {
            return None;
        }
        Some(d as i64)
    }

    /// JavaScript truthiness (`if (value)`).
    pub fn truthy(&self) -> bool {
        match self {
            JsonValue::Null => false,
            JsonValue::Bool(b) => *b,
            JsonValue::Num(n) => *n != 0.0 && !n.is_nan(),
            JsonValue::Str(s) => !s.is_empty(),
            JsonValue::Arr(_) | JsonValue::Obj(_) => true,
        }
    }

    /// JavaScript's `String(value)`.
    pub fn js_string(&self) -> String {
        match self {
            JsonValue::Null => "null".into(),
            JsonValue::Bool(b) => b.to_string(),
            JsonValue::Num(n) => js_number_to_string(*n),
            JsonValue::Str(s) => s.clone(),
            JsonValue::Obj(_) => "[object Object]".into(),
            JsonValue::Arr(items) => items
                .iter()
                .map(|v| {
                    if *v == JsonValue::Null {
                        String::new()
                    } else {
                        v.js_string()
                    }
                })
                .collect::<Vec<_>>()
                .join(","),
        }
    }
}

/// Shortest round-trip digits and the exponent of the first one, for a finite
/// positive double. Where two candidates are equally close to the exact value,
/// ECMAScript takes the even one; Rust's `{:e}` may take the other.
fn shortest_digits(x: f64) -> (String, i64) {
    let split = |sci: &str| -> (String, i64) {
        let (mantissa, exp) = sci.split_once('e').unwrap_or((sci, "0"));
        let digits = mantissa.chars().filter(|c| c.is_ascii_digit()).collect();
        (digits, exp.parse().unwrap_or(0))
    };
    let (digits, e) = split(&format!("{x:e}"));
    // A tie needs the exact value to end in a 5 one place past the shortest
    // digits; one more correctly rounded digit shows the candidates cheaply.
    let (longer, longer_e) = split(&format!("{:.*e}", digits.len(), x));
    if longer_e != e || !longer.ends_with('5') {
        return (digits, e);
    }
    // 1100 places hold every double exactly (the longest needs 767).
    let (exact, exact_e) = split(&format!("{x:.1100e}"));
    let k = digits.len();
    if exact_e != e || !exact[k..].starts_with('5') || exact[k + 1..].bytes().any(|b| b != b'0') {
        return (digits, e);
    }
    let low = exact[..k].to_owned();
    let Some((high, high_e)) = increment(&low, e) else {
        return (digits, e);
    };
    let even = |d: &str| {
        d.bytes()
            .last()
            .is_some_and(|b| (b - b'0').is_multiple_of(2))
    };
    let (pick, pick_e) = if even(&low) { (low, e) } else { (high, high_e) };
    let pick = pick.trim_end_matches('0').to_owned();
    if pick.is_empty() {
        return (digits, e);
    }
    let back = format!("{}.{}e{pick_e}", &pick[..1], &pick[1..]).parse::<f64>();
    if back == Ok(x) {
        (pick, pick_e)
    } else {
        (digits, e)
    }
}

/// `digits` plus one in its last place; a carry out of the first digit raises the exponent.
fn increment(digits: &str, e: i64) -> Option<(String, i64)> {
    let mut bytes = digits.as_bytes().to_vec();
    for b in bytes.iter_mut().rev() {
        if *b == b'9' {
            *b = b'0';
        } else {
            *b += 1;
            return Some((String::from_utf8(bytes).ok()?, e));
        }
    }
    bytes.insert(0, b'1');
    bytes.pop();
    Some((String::from_utf8(bytes).ok()?, e + 1))
}

/// `Number.prototype.toString()` for a finite or non-finite double.
pub fn js_number_to_string(n: f64) -> String {
    if n.is_nan() {
        return "NaN".into();
    }
    if n == 0.0 {
        return "0".into();
    }
    if n.is_infinite() {
        return if n > 0.0 {
            "Infinity".into()
        } else {
            "-Infinity".into()
        };
    }
    let sign = if n < 0.0 { "-" } else { "" };
    // Shortest round-trip digits and exponent, as ECMAScript's Number::toString.
    let (digits, e) = shortest_digits(n.abs());
    let k = digits.len() as i64;
    let point = e + 1; // ECMAScript's n: the decimal point sits after this many digits
    let body = if k <= point && point <= 21 {
        format!("{digits}{}", "0".repeat((point - k) as usize))
    } else if 0 < point && point <= 21 {
        format!(
            "{}.{}",
            &digits[..point as usize],
            &digits[point as usize..]
        )
    } else if -6 < point && point <= 0 {
        format!("0.{}{digits}", "0".repeat((-point) as usize))
    } else {
        let exp = point - 1;
        let exp = if exp >= 0 {
            format!("+{exp}")
        } else {
            exp.to_string()
        };
        if k == 1 {
            format!("{digits}e{exp}")
        } else {
            format!("{}.{}e{exp}", &digits[..1], &digits[1..])
        }
    };
    format!("{sign}{body}")
}

/// Where `JSON.parse` would throw, or beyond [`MAX_DEPTH`] levels of nesting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsonParseError(pub &'static str);

impl std::fmt::Display for JsonParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for JsonParseError {}

pub fn parse(text: &str) -> Result<JsonValue, JsonParseError> {
    let mut p = Parser {
        s: text.as_bytes(),
        pos: 0,
    };
    p.skip_whitespace();
    let value = p.value(0)?;
    p.skip_whitespace();
    if p.pos != p.s.len() {
        return Err(JsonParseError("Unexpected text after JSON value"));
    }
    Ok(value)
}

/// UTF-8 bytes as `TextDecoder` reads them: malformed input is replaced, a
/// leading BOM dropped.
pub fn parse_utf8(bytes: &[u8]) -> Result<JsonValue, JsonParseError> {
    let text = String::from_utf8_lossy(bytes);
    parse(text.strip_prefix('\u{feff}').unwrap_or(&text))
}

/// Serializes like `JSON.stringify`: no spaces, fields in their order.
pub fn stringify(value: &JsonValue) -> String {
    let mut out = String::new();
    write_value(&mut out, value);
    out
}

/// Builds an object in field order; `None` values are left out, as
/// `JSON.stringify` leaves out `undefined`.
pub fn obj<const N: usize>(fields: [(&str, Option<JsonValue>); N]) -> JsonValue {
    let mut o = JsonObject::new();
    for (k, v) in fields {
        if let Some(v) = v {
            o.insert(k, v);
        }
    }
    JsonValue::Obj(o)
}

pub fn str(value: impl Into<String>) -> JsonValue {
    JsonValue::Str(value.into())
}

pub fn num(value: i64) -> JsonValue {
    JsonValue::Num(value as f64)
}

fn write_value(out: &mut String, value: &JsonValue) {
    match value {
        JsonValue::Null => out.push_str("null"),
        JsonValue::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        JsonValue::Num(n) => {
            if n.is_finite() {
                out.push_str(&js_number_to_string(*n));
            } else {
                out.push_str("null");
            }
        }
        JsonValue::Str(s) => write_string(out, s),
        JsonValue::Arr(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_value(out, item);
            }
            out.push(']');
        }
        JsonValue::Obj(o) => {
            out.push('{');
            for (i, (k, v)) in o.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_string(out, k);
                out.push(':');
                write_value(out, v);
            }
            out.push('}');
        }
    }
}

fn write_string(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

struct Parser<'a> {
    s: &'a [u8],
    pos: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.s.get(self.pos).copied()
    }

    fn skip_whitespace(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
    }

    fn value(&mut self, depth: usize) -> Result<JsonValue, JsonParseError> {
        if depth > MAX_DEPTH {
            return Err(JsonParseError("JSON nested too deeply"));
        }
        match self.peek() {
            None => Err(JsonParseError("Unexpected end of JSON")),
            Some(b'{') => self.object(depth),
            Some(b'[') => self.array(depth),
            Some(b'"') => Ok(JsonValue::Str(self.string()?)),
            Some(b't') => self.literal("true", JsonValue::Bool(true)),
            Some(b'f') => self.literal("false", JsonValue::Bool(false)),
            Some(b'n') => self.literal("null", JsonValue::Null),
            Some(b'-' | b'0'..=b'9') => self.number(),
            Some(_) => Err(JsonParseError("Unexpected character in JSON")),
        }
    }

    fn literal(&mut self, word: &str, value: JsonValue) -> Result<JsonValue, JsonParseError> {
        if !self.s[self.pos..].starts_with(word.as_bytes()) {
            return Err(JsonParseError("Unexpected token in JSON"));
        }
        self.pos += word.len();
        Ok(value)
    }

    fn object(&mut self, depth: usize) -> Result<JsonValue, JsonParseError> {
        self.pos += 1;
        let mut fields: Vec<(String, JsonValue)> = Vec::new();
        // Position of each key, so a repeated key is found without a scan.
        let mut index: HashMap<String, usize> = HashMap::new();
        self.skip_whitespace();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonValue::Obj(JsonObject { fields }));
        }
        loop {
            self.skip_whitespace();
            if self.peek() != Some(b'"') {
                return Err(JsonParseError("Expected a property name"));
            }
            let key = self.string()?;
            self.skip_whitespace();
            if self.peek() != Some(b':') {
                return Err(JsonParseError("Expected ':'"));
            }
            self.pos += 1;
            self.skip_whitespace();
            let value = self.value(depth + 1)?;
            // A repeated key keeps its first position and takes the last value, as in JS.
            match index.get(&key) {
                Some(&i) => fields[i].1 = value,
                None => {
                    index.insert(key.clone(), fields.len());
                    fields.push((key, value));
                }
            }
            self.skip_whitespace();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonValue::Obj(JsonObject { fields }));
                }
                _ => return Err(JsonParseError("Expected ',' or '}'")),
            }
        }
    }

    fn array(&mut self, depth: usize) -> Result<JsonValue, JsonParseError> {
        self.pos += 1;
        let mut items = Vec::new();
        self.skip_whitespace();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonValue::Arr(items));
        }
        loop {
            self.skip_whitespace();
            items.push(self.value(depth + 1)?);
            self.skip_whitespace();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonValue::Arr(items));
                }
                _ => return Err(JsonParseError("Expected ',' or ']'")),
            }
        }
    }

    fn hex4(&mut self) -> Result<u32, JsonParseError> {
        let digits = self
            .s
            .get(self.pos..self.pos + 4)
            .ok_or(JsonParseError("Bad unicode escape"))?;
        let mut code = 0;
        for &d in digits {
            code = (code << 4)
                | (d as char)
                    .to_digit(16)
                    .ok_or(JsonParseError("Bad unicode escape"))?;
        }
        self.pos += 4;
        Ok(code)
    }

    fn string(&mut self) -> Result<String, JsonParseError> {
        self.pos += 1;
        let mut out = String::new();
        loop {
            // Copy the run of plain characters at once. The input is a &str, so
            // any run that stops at an ASCII byte is valid UTF-8.
            let start = self.pos;
            while let Some(c) = self.peek() {
                if c == b'"' || c == b'\\' || c < 0x20 {
                    break;
                }
                self.pos += 1;
            }
            out.push_str(
                std::str::from_utf8(&self.s[start..self.pos])
                    .map_err(|_| JsonParseError("Invalid UTF-8"))?,
            );
            match self.peek() {
                None => return Err(JsonParseError("Unterminated string")),
                Some(b'"') => {
                    self.pos += 1;
                    return Ok(out);
                }
                Some(b'\\') => {
                    self.pos += 1;
                    let e = self.peek().ok_or(JsonParseError("Unterminated escape"))?;
                    self.pos += 1;
                    match e {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let unit = self.hex4()?;
                            out.push(self.utf16_unit(unit)?);
                        }
                        _ => return Err(JsonParseError("Bad escape")),
                    }
                }
                Some(_) => return Err(JsonParseError("Control character in string")),
            }
        }
    }

    // A `\uXXXX` escape. A high surrogate pairs with an immediately following
    // `\uXXXX` low surrogate; any unpaired surrogate becomes U+FFFD.
    fn utf16_unit(&mut self, unit: u32) -> Result<char, JsonParseError> {
        if (0xD800..0xDC00).contains(&unit) && self.s.get(self.pos..self.pos + 2) == Some(b"\\u") {
            let save = self.pos;
            self.pos += 2;
            let low = self.hex4()?;
            if (0xDC00..0xE000).contains(&low) {
                let cp = 0x10000 + ((unit - 0xD800) << 10) + (low - 0xDC00);
                return Ok(char::from_u32(cp).unwrap_or('\u{fffd}'));
            }
            self.pos = save;
        }
        Ok(char::from_u32(unit).unwrap_or('\u{fffd}'))
    }

    fn digits(&mut self) -> usize {
        let start = self.pos;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
        self.pos - start
    }

    fn number(&mut self) -> Result<JsonValue, JsonParseError> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        if self.peek() == Some(b'0') {
            self.pos += 1;
        } else if self.digits() == 0 {
            return Err(JsonParseError("Bad number"));
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            if self.digits() == 0 {
                return Err(JsonParseError("Bad number"));
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if self.digits() == 0 {
                return Err(JsonParseError("Bad number"));
            }
        }
        // The grammar above is ASCII only. Rust's conversion is correctly
        // rounded, as JavaScript's is.
        let text = std::str::from_utf8(&self.s[start..self.pos])
            .map_err(|_| JsonParseError("Bad number"))?;
        text.parse::<f64>()
            .map(JsonValue::Num)
            .map_err(|_| JsonParseError("Bad number"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grammar_matches_json_parse() {
        for ok in [
            "0",
            "-0",
            "1.5e3",
            "\"\\u00e9\"",
            "[]",
            "{}",
            " {\"a\" : [1, {\"b\":null}]} ",
            "true",
            "-1E-2",
        ] {
            assert!(parse(ok).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "01",
            "1.",
            ".5",
            "+1",
            "[1,]",
            "{\"a\":1,}",
            "{a:1}",
            "'x'",
            "\"\t\"",
            "nul",
            "1 2",
            "\"\\x\"",
            "NaN",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn repeated_keys_keep_first_position_and_last_value() {
        let v = parse(r#"{"type":"meta","a":1,"type":"done"}"#).unwrap();
        assert_eq!(stringify(&v), r#"{"type":"done","a":1}"#);
    }

    #[test]
    fn depth_is_bounded() {
        let ok = format!("{}{}", "[".repeat(MAX_DEPTH + 1), "]".repeat(MAX_DEPTH + 1));
        assert!(parse(&ok).is_ok());
        let deep = format!("{}{}", "[".repeat(MAX_DEPTH + 2), "]".repeat(MAX_DEPTH + 2));
        assert!(parse(&deep).is_err());
    }

    #[test]
    fn surrogates() {
        assert_eq!(parse(r#""\ud83d\ude00""#).unwrap(), str("😀"));
        assert_eq!(parse(r#""\ud83dx""#).unwrap(), str("\u{fffd}x"));
        assert_eq!(parse(r#""\ude00""#).unwrap(), str("\u{fffd}"));
        assert_eq!(parse(r#""\ud83d\u0041""#).unwrap(), str("\u{fffd}A"));
    }

    #[test]
    fn utf8_input_like_text_decoder() {
        assert_eq!(parse_utf8(b"\xef\xbb\xbf\"a\"").unwrap(), str("a"));
        assert_eq!(parse_utf8(b"\"a\xffb\"").unwrap(), str("a\u{fffd}b"));
    }

    #[test]
    fn stringify_like_json_stringify() {
        let v = obj([
            ("type", Some(str("meta"))),
            ("skip", None),
            ("name", Some(str("q\"\\\u{1}\n é"))),
            ("n", Some(num(3))),
        ]);
        assert_eq!(
            stringify(&v),
            r#"{"type":"meta","name":"q\"\\\u0001\n é","n":3}"#
        );
        assert_eq!(stringify(&JsonValue::Num(1.5)), "1.5");
        assert_eq!(stringify(&JsonValue::Num(f64::NAN)), "null");
    }

    #[test]
    fn numbers_print_as_javascript_does() {
        for (n, s) in [
            (0.0, "0"),
            (-0.0, "0"),
            (3.0, "3"),
            (-42.0, "-42"),
            (1.5, "1.5"),
            (0.1, "0.1"),
            (1e21, "1e+21"),
            (1.5e21, "1.5e+21"),
            (1e20, "100000000000000000000"),
            (1e-6, "0.000001"),
            (1e-7, "1e-7"),
            (1.25e-7, "1.25e-7"),
            (123456.789, "123456.789"),
            (9007199254740993.0, "9007199254740992"),
            // Ties between two shortest candidates go to the even digit, as in V8.
            (2f64.powi(-25), "2.9802322387695312e-8"),
            (f64::from_bits(0xc31ea8d22770c7b1), "-2157467464905196.2"),
            (f64::from_bits(0xc31f13665f552f8d), "-2186763671260131.2"),
        ] {
            assert_eq!(js_number_to_string(n), s, "{n}");
        }
    }

    #[test]
    fn safe_integers() {
        assert_eq!(JsonValue::Num(3.0).as_safe_integer(), Some(3));
        assert_eq!(
            JsonValue::Num(MAX_SAFE_INTEGER).as_safe_integer(),
            Some(9_007_199_254_740_991)
        );
        assert_eq!(
            JsonValue::Num(MAX_SAFE_INTEGER + 1.0).as_safe_integer(),
            None
        );
        assert_eq!(JsonValue::Num(1.5).as_safe_integer(), None);
        assert_eq!(str("3").as_safe_integer(), None);
    }

    #[test]
    fn debug_shows_shape_not_content() {
        let v = parse(r#"{"name":"secret.pdf","n":[1,2]}"#).unwrap();
        let shown = format!("{v:?}");
        assert_eq!(shown, "Obj(2 fields)");
        assert_eq!(
            format!("{:?}", JsonValue::Str("secret".into())),
            "Str(6 bytes)"
        );
    }
}
