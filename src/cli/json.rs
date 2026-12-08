//! 手写 JSON 输出（项目没有 serde 依赖）。
//!
//! REQ-092：`--json` 输出里所有非 ASCII 一律转成 `\uXXXX`（增补平面拆成
//! UTF-16 代理对），这样在 GBK 代码页的 Windows 控制台重定向到文件后仍是
//! 纯 ASCII、且是合法 JSON。

use std::fmt::Write as _;

/// 把字符串序列化成 JSON 字符串字面量，非 ASCII 全部 `\uXXXX`。
pub fn jstr(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0C}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 || (c as u32) == 0x7F => {
                let _ = write!(out, "\\u{:04X}", c as u32);
            }
            c if (c as u32) < 0x80 => out.push(c),
            c => {
                let mut buf = [0u16; 2];
                for unit in c.encode_utf16(&mut buf) {
                    let _ = write!(out, "\\u{unit:04X}");
                }
            }
        }
    }
    out.push('"');
    out
}

/// 可选分隔符：`Some(',')` → `","`，`None` → `null`。
pub fn jdelim(d: Option<char>) -> String {
    match d {
        Some(c) => jstr(&c.to_string()),
        None => "null".to_string(),
    }
}

pub fn jarr(items: &[String]) -> String {
    let mut out = String::from("[");
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&jstr(item));
    }
    out.push(']');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_passthrough() {
        assert_eq!(jstr("abc"), "\"abc\"");
    }

    #[test]
    fn escapes_quote_backslash_and_controls() {
        assert_eq!(jstr("a\"b\\c\n\t"), "\"a\\\"b\\\\c\\n\\t\"");
        assert_eq!(jstr("\u{01}"), "\"\\u0001\"");
        assert_eq!(jstr("\u{7F}"), "\"\\u007F\"");
    }

    #[test]
    fn non_ascii_is_escaped() {
        assert_eq!(jstr("北京"), "\"\\u5317\\u4EAC\"");
        assert_eq!(jstr("é"), "\"\\u00E9\"");
        // U+1F600 拆成 UTF-16 代理对
        assert_eq!(jstr("😀"), "\"\\uD83D\\uDE00\"");
    }

    #[test]
    fn output_is_pure_ascii() {
        let s = jstr("中文,é,😀,a\tb");
        assert!(s.is_ascii(), "JSON 输出不是纯 ASCII：{s}");
    }

    #[test]
    fn delimiter_null_and_char() {
        assert_eq!(jdelim(Some(',')), "\",\"");
        assert_eq!(jdelim(None), "null");
    }
}
