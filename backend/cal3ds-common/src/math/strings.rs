// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `common-math-strings`: text helpers, `ParamPackage` and URLs.
//!
//! Much of `common/string_util.h` is the standard library in Rust:
//!
//! | C++ | Rust |
//! |---|---|
//! | `ToLower`, `ToUpper` | `to_ascii_lowercase`, `to_ascii_uppercase` |
//! | `SplitString` | `split_terminator`, which drops the empty field at the end as well |
//! | `TabsToSpaces(n, s)`, `ReplaceAll` | `replace` |
//! | `EndsWith`, `ComparePartialString` | `ends_with`, `==` |
//! | `TruncateString` | `trim_end_matches('\0')` |
//! | `BuildCompleteFilename` | `Path::join`, but there an absolute name replaces the folder |
//! | `UTF8ToUTF16` | `encode_utf16` |
//! | `StringFromBool` | `if value { "True" } else { "False" }` |
//!
//! `NormalizeNFDToNFC` is for the file systems of macOS and has no counterpart.

use std::collections::BTreeMap;

/// Without spaces, tabs and line ends around it. `str::trim` would also take the wide space of Japanese text.
pub fn strip_spaces(text: &str) -> &str {
    text.trim_matches([' ', '\t', '\r', '\n'])
}
/// Without the quotes around it, if there are any on both sides.
pub fn strip_quotes(text: &str) -> &str {
    match text.strip_prefix('"') {
        Some("") => "",
        Some(rest) => rest.strip_suffix('"').unwrap_or(text),
        None => text,
    }
}

/// `C:/Windows/winhelp.exe` to `C:/Windows/`, `winhelp` and `.exe`. The three parts make up the whole again.
pub fn split_path(path: &str) -> (&str, &str, &str) {
    // On Windows `C:` alone is a folder too.
    let separators: &[char] = if cfg!(windows) { &['/', ':'] } else { &['/'] };
    let (folder, file) = path.split_at(path.rfind(separators).map_or(0, |at| at + 1));
    let (name, extension) = file.split_at(file.rfind('.').unwrap_or(file.len()));
    (folder, name, extension)
}

/// Upper-case digits, with a space after every `group` bytes unless that is 0.
pub fn bytes_to_hex(data: &[u8], group: usize) -> String {
    use std::fmt::Write;
    let mut text = String::with_capacity(data.len() * 3);
    for (i, byte) in data.iter().enumerate() {
        if group != 0 && i != 0 && i % group == 0 {
            text.push(' ');
        }
        let _ = write!(text, "{byte:02X}");
    }
    text
}

/// All of the text, with its NULs. Leaves out what is no valid UTF-16, as the C++ does: a low surrogate alone, and a high
/// one together with the unit after it.
pub fn utf16_to_string(units: &[u16]) -> String {
    let mut units = units.iter().copied();
    let mut text = String::with_capacity(units.len());
    while let Some(unit) = units.next() {
        let decoded = match unit {
            0xD800..=0xDBFF => units.next().and_then(|low| char::decode_utf16([unit, low]).next()?.ok()),
            _ => char::from_u32(unit.into()),
        };
        text.extend(decoded);
    }
    text
}
/// UTF-16 of the console, up to the first NUL.
pub fn utf16_until_nul(units: &[u16]) -> String {
    utf16_to_string(units.split(|&unit| unit == 0).next().unwrap_or_default())
}
/// NUL-terminated and zero-filled; a longer text is cut between characters.
pub fn copy_utf16(out: &mut [u16], text: &str) {
    out.fill(0);
    let room = out.len().saturating_sub(1);
    let mut at = 0;
    for character in text.chars() {
        let end = at + character.len_utf16();
        if end > room {
            break;
        }
        character.encode_utf16(&mut out[at..end]);
        at = end;
    }
}
/// Bytes up to the first NUL. U+FFFD stands for what is no UTF-8.
pub fn text_until_nul(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes.split(|&byte| byte == 0).next().unwrap_or_default()).into_owned()
}

/// `key:value,key:value` strings of input mappings and camera settings.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ParamPackage(pub BTreeMap<String, String>);

/// Stands for a package without entries, because frontends take an empty text for "not set".
const EMPTY_PACKAGE: &str = "[empty]";

impl ParamPackage {
    /// Skips what is no pair. That includes a key with an empty value, as in the C++.
    pub fn parse(text: &str) -> Self {
        let mut package = Self::default();
        if text == EMPTY_PACKAGE {
            return package;
        }
        // `$` last: `$2` may make a `$` that has a 0 or 1 behind it.
        let unescape = |part: &str| part.replace("$0", ":").replace("$1", ",").replace("$2", "$");
        for pair in text.split_terminator(',') {
            let mut parts = pair.split_terminator(':');
            match (parts.next(), parts.next(), parts.next()) {
                (Some(key), Some(value), None) => package.set(&unescape(key), unescape(value)),
                _ => log::error!("invalid key pair {pair}"),
            }
        }
        package
    }
    pub fn serialize(&self) -> String {
        if self.0.is_empty() {
            return EMPTY_PACKAGE.to_owned();
        }
        let escape = |part: &str| part.replace('$', "$2").replace(',', "$1").replace(':', "$0");
        let pairs: Vec<_> = self.0.iter().map(|(key, value)| format!("{}:{}", escape(key), escape(value))).collect();
        pairs.join(",")
    }

    pub fn has(&self, key: &str) -> bool {
        self.0.contains_key(key)
    }
    pub fn get(&self, key: &str) -> Option<&str> {
        self.0.get(key).map(String::as_str)
    }
    /// The number that the value starts with. `None` also for a value without one, or one that does not fit.
    pub fn get_int(&self, key: &str) -> Option<i32> {
        self.number(key, leading_int)
    }
    /// As [`Self::get_int`]. Does not know the hexadecimal floats of C, which nothing writes.
    pub fn get_float(&self, key: &str) -> Option<f32> {
        self.number(key, leading_float)
    }
    fn number<T>(&self, key: &str, parse: fn(&str) -> Option<T>) -> Option<T> {
        let value = self.get(key)?;
        let number = parse(value);
        if number.is_none() {
            log::error!("failed to convert {value} of {key} to a number");
        }
        number
    }

    pub fn set(&mut self, key: &str, value: impl Into<String>) {
        self.0.insert(key.to_owned(), value.into());
    }
    pub fn set_int(&mut self, key: &str, value: i32) {
        self.set(key, value.to_string());
    }
    /// Six decimals, as in the C++.
    pub fn set_float(&mut self, key: &str, value: f32) {
        self.set(key, format!("{value:.6}"));
    }
    pub fn erase(&mut self, key: &str) {
        self.0.remove(key);
    }
}

/// Without the white space of C in front.
fn skip_space(text: &str) -> &str {
    text.trim_start_matches([' ', '\t', '\n', '\x0B', '\x0C', '\r'])
}
/// Length of the sign and the digits in front, and whether there is a digit.
fn signed_digits(text: &str) -> (usize, bool) {
    let sign = usize::from(text.starts_with(['+', '-']));
    let digits = text[sign..].bytes().take_while(u8::is_ascii_digit).count();
    (sign + digits, digits != 0)
}
/// `std::stoi`.
fn leading_int(text: &str) -> Option<i32> {
    let text = skip_space(text);
    text[..signed_digits(text).0].parse().ok()
}
/// `std::stof`.
fn leading_float(text: &str) -> Option<f32> {
    let text = skip_space(text);
    let unsigned = text.trim_start_matches(['+', '-']);
    let sign = text.len() - unsigned.len();
    if sign > 1 {
        return None;
    }
    for word in ["infinity", "inf", "nan"] {
        if unsigned.get(..word.len()).is_some_and(|start| start.eq_ignore_ascii_case(word)) {
            return text[..sign + word.len()].parse().ok();
        }
    }
    let count = |from: usize| text[from..].bytes().take_while(u8::is_ascii_digit).count();
    let mut end = sign + count(sign);
    if text[end..].starts_with('.') {
        end += 1 + count(end + 1);
    }
    let mantissa = &text[sign..end];
    if text[end..].starts_with(['e', 'E'])
        && let (length, true) = signed_digits(&text[end + 1..])
    {
        end += 1 + length;
    }
    let value: f32 = text[..end].parse().ok()?;
    let vanished = value == 0.0 && mantissa.contains(|digit| matches!(digit, '1'..='9'));
    (value.is_finite() && !vanished).then_some(value)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SplitUrl {
    pub https: bool,
    pub host: String,
    pub port: u16,
    pub path: String,
}
/// Parses a URL without following it. `None` if it has no host.
///
/// Without a scheme it is HTTP, and without a path the path is `/`. What is no port number counts as none, which gives the
/// one of the scheme; only an empty one is 0, as in the C++.
pub fn split_url(url: &str) -> Option<SplitUrl> {
    let (https, rest) = match url.split_once("://") {
        Some((scheme, rest)) => (scheme.starts_with("https"), rest),
        None => (false, url),
    };
    let (address, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let (host, port) = match address.split_once(':') {
        Some((host, "")) => (host, Some(0)),
        Some((host, port)) => (host, skip_space(port).parse().ok()),
        None => (address, None),
    };
    (!host.is_empty()).then(|| SplitUrl {
        https,
        host: host.to_owned(),
        port: port.unwrap_or(if https { 443 } else { 80 }),
        path: if path.is_empty() { "/" } else { path }.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stripping() {
        assert_eq!(strip_spaces(" \t hej \r\n"), "hej");
        assert_eq!(strip_spaces(" \t"), "");
        assert_eq!(strip_spaces("\u{3000}a "), "\u{3000}a");
        for (quoted, bare) in [("\"a\"", "a"), ("\"\"", ""), ("\"", ""), ("\"a", "\"a"), ("a\"", "a\""), ("", "")] {
            assert_eq!(strip_quotes(quoted), bare);
        }
    }

    #[test]
    fn paths_split_in_three() {
        assert_eq!(split_path("C:/Windows/winhelp.exe"), ("C:/Windows/", "winhelp", ".exe"));
        assert_eq!(split_path("/a.b/c"), ("/a.b/", "c", ""));
        assert_eq!(split_path("a.tar.gz"), ("", "a.tar", ".gz"));
        assert_eq!(split_path("/x/.nomedia"), ("/x/", "", ".nomedia"));
        assert_eq!(split_path("/x/"), ("/x/", "", ""));
        assert_eq!(split_path(""), ("", "", ""));
        assert_eq!(split_path("C:a").0, if cfg!(windows) { "C:" } else { "" });
    }

    #[test]
    fn split_terminator_is_split_string() {
        let split = |text: &'static str| text.split_terminator(',').collect::<Vec<_>>();
        assert_eq!(split(""), [""; 0]);
        assert_eq!(split(","), [""]);
        assert_eq!(split("a,"), ["a"]);
        assert_eq!(split(",a,,"), ["", "a", ""]);
    }

    #[test]
    fn hex_groups() {
        assert_eq!(bytes_to_hex(&[], 4), "");
        assert_eq!(bytes_to_hex(&[1, 0xAB, 3], 0), "01AB03");
        assert_eq!(bytes_to_hex(&[1, 2, 3, 4, 5], 2), "0102 0304 05");
    }

    #[test]
    fn utf16_both_ways() {
        let units: Vec<u16> = "Zelda \u{1F5E1} \u{305B}\0rest".encode_utf16().collect();
        assert_eq!(utf16_until_nul(&units), "Zelda \u{1F5E1} \u{305B}");
        assert_eq!(utf16_to_string(&units), "Zelda \u{1F5E1} \u{305B}\0rest");
        assert_eq!(utf16_until_nul(&[]), "");
        // Lone surrogates.
        assert_eq!(utf16_to_string(&[0x41, 0xDC00, 0x42]), "AB");
        assert_eq!(utf16_to_string(&[0xD800, 0x41, 0x42]), "B");
        assert_eq!(utf16_to_string(&[0x41, 0xD800]), "A");

        let mut out = [7; 4];
        copy_utf16(&mut out, "ab");
        assert_eq!(out, [0x61, 0x62, 0, 0]);
        copy_utf16(&mut out, "abcd");
        assert_eq!(out, [0x61, 0x62, 0x63, 0]);
        copy_utf16(&mut out, "ab\u{1F5E1}c"); // The pair does not fit, and nothing after it may move up.
        assert_eq!(out, [0x61, 0x62, 0, 0]);
        copy_utf16(&mut out[..1], "a");
        assert_eq!(out[0], 0);
        copy_utf16(&mut [], "a");
    }

    #[test]
    fn text_ends_at_nul() {
        assert_eq!(text_until_nul(b"abc\0def"), "abc");
        assert_eq!(text_until_nul(b"abc"), "abc");
        assert_eq!(text_until_nul(b"\xFFa"), "\u{FFFD}a");
    }

    // src/tests/common/param_package.cpp
    #[test]
    #[allow(clippy::approx_constant)]
    fn param_package() {
        let mut original = ParamPackage::default();
        for (key, value) in [("abc", "xyz"), ("def", "42"), ("jkl", "$$:1:$2$,3")] {
            original.set(key, value);
        }
        original.set_float("ghi", 3.14);
        let copy = ParamPackage::parse(&original.serialize());
        assert_eq!(copy.get("abc"), Some("xyz"));
        assert_eq!(copy.get_int("def"), Some(42));
        assert!((copy.get_float("ghi").unwrap() - 3.14).abs() < 0.01);
        assert_eq!(copy.get("jkl"), Some("$$:1:$2$,3"));
        assert_eq!(copy.get("mno"), None);
        assert_eq!(copy.get_int("abc"), None);
    }

    #[test]
    fn param_package_text() {
        let mut package = ParamPackage::default();
        assert_eq!(package.serialize(), "[empty]");
        assert_eq!(ParamPackage::parse("[empty]"), package);
        assert_eq!(ParamPackage::parse(""), package);
        package.set("b:", "$0,");
        package.set_int("a", -7);
        package.set_float("c", 0.0078125);
        assert_eq!(package.serialize(), "a:-7,b$0:$20$1,c:0.007812");
        assert_eq!(ParamPackage::parse(&package.serialize()), package);
        package.erase("a");
        assert!(package.has("b:") && !package.has("a"));
        // Pairs without a value or with too much are left out, the rest stays; the last of two wins.
        let odd = ParamPackage::parse("a:1,b,c:,d:2:3,,:e,a:4,");
        assert_eq!(odd.0, BTreeMap::from([(String::new(), "e".into()), ("a".into(), "4".into())]));
    }

    #[test]
    fn numbers_as_c_reads_them() {
        for (text, int) in [
            ("42", Some(42)),
            (" \t+7px", Some(7)),
            ("-3.9", Some(-3)),
            ("0x10", Some(0)),
            ("-2147483648", Some(i32::MIN)),
            ("2147483648", None),
            ("", None),
            ("-", None),
            ("x1", None),
        ] {
            assert_eq!(leading_int(text), int, "{text}");
        }
        for (text, float) in [
            ("3.5", Some(3.5)),
            (" -.5e1x", Some(-5.0)),
            ("5.", Some(5.0)),
            ("2e", Some(2.0)),
            ("2e+", Some(2.0)),
            ("1,5", Some(1.0)),
            ("0.000", Some(0.0)),
            ("0e9", Some(0.0)),
            ("-Infinity", Some(f32::NEG_INFINITY)),
            ("1e50", None),
            ("1e-60", None),
            (".", None),
            ("--1", None),
            ("e5", None),
            ("\u{e9}", None),
        ] {
            assert_eq!(leading_float(text), float, "{text}");
        }
        assert!(leading_float("nan").unwrap().is_nan());
    }

    #[test]
    fn urls() {
        let url = |https, host: &str, port, path: &str| {
            Some(SplitUrl { https, host: host.to_owned(), port, path: path.to_owned() })
        };
        assert_eq!(split_url("https://citra-emu.org:443/index.html"), url(true, "citra-emu.org", 443, "/index.html"));
        assert_eq!(split_url("https://a.b"), url(true, "a.b", 443, "/"));
        assert_eq!(split_url("http://a.b/c:9/d://e"), url(false, "a.b", 80, "/c:9/d://e"));
        assert_eq!(split_url("a.b:8080/x"), url(false, "a.b", 8080, "/x"));
        for bad in ["80x", "x", "-1", "99999"] {
            assert_eq!(split_url(&format!("https://a.b:{bad}/")), url(true, "a.b", 443, "/"), "{bad}");
        }
        assert_eq!(split_url("http://a.b:/"), url(false, "a.b", 0, "/"));
        assert_eq!(split_url("https:///x"), None);
        assert_eq!(split_url(""), None);
    }
}
