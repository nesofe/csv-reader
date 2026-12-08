//! 文本文件（csv / tsv / txt）的写回：编码、分隔符、引号、换行。
//!
//! 编码必须与打开时一致（REQ-034）。无法编码的字符直接拒绝保存，
//! 不做 `?` 替换，避免静默改坏用户数据。

use std::io::Write;
use std::path::Path;

use super::{map_io_error, WriteError};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TextEnc {
    Utf8,
    Utf8Bom,
    Gbk,
    Utf16Le,
    Utf16Be,
    Latin1,
}

impl TextEnc {
    pub(crate) fn from_name(name: &str) -> Option<Self> {
        let n = name.trim().to_ascii_lowercase();
        Some(match n.as_str() {
            "utf-8" | "utf8" => TextEnc::Utf8,
            "utf-8 bom" | "utf8 bom" | "utf-8bom" => TextEnc::Utf8Bom,
            "gbk" | "gb18030" | "gb2312" => TextEnc::Gbk,
            "utf-16le" | "utf-16-le" | "utf16le" => TextEnc::Utf16Le,
            "utf-16be" | "utf-16-be" | "utf16be" => TextEnc::Utf16Be,
            "latin-1" | "latin1" | "iso-8859-1" | "windows-1252" => TextEnc::Latin1,
            _ => return None,
        })
    }

    fn bom(self) -> Option<&'static [u8]> {
        match self {
            TextEnc::Utf8Bom => Some(&[0xEF, 0xBB, 0xBF]),
            TextEnc::Utf16Le => Some(&[0xFF, 0xFE]),
            TextEnc::Utf16Be => Some(&[0xFE, 0xFF]),
            _ => None,
        }
    }

    fn encode(self, s: &str) -> Result<Vec<u8>, WriteError> {
        match self {
            TextEnc::Utf8 | TextEnc::Utf8Bom => Ok(s.as_bytes().to_vec()),
            TextEnc::Gbk => {
                let (cow, _, had_errors) = encoding_rs::GBK.encode(s);
                if had_errors {
                    Err(unencodable("GBK"))
                } else {
                    Ok(cow.into_owned())
                }
            }
            TextEnc::Latin1 => {
                let (cow, _, had_errors) = encoding_rs::WINDOWS_1252.encode(s);
                if had_errors {
                    Err(unencodable("Latin-1"))
                } else {
                    Ok(cow.into_owned())
                }
            }
            TextEnc::Utf16Le => Ok(s
                .encode_utf16()
                .flat_map(|u| u.to_le_bytes())
                .collect::<Vec<u8>>()),
            TextEnc::Utf16Be => Ok(s
                .encode_utf16()
                .flat_map(|u| u.to_be_bytes())
                .collect::<Vec<u8>>()),
        }
    }
}

fn unencodable(enc: &str) -> WriteError {
    WriteError::WriteFailed(format!(
        "内容包含 {enc} 编码无法表示的字符，已取消保存；原文件未被修改"
    ))
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Spec {
    pub enc: TextEnc,
    pub delim: char,
    pub crlf: bool,
}

/// 按 RFC 4180 语义写回：字段含分隔符 / 引号 / 换行时加引号，内部 `"` 双写。
pub(crate) fn write_all<W: Write>(
    w: &mut W,
    spec: &Spec,
    rows: &[Vec<String>],
    target: &Path,
) -> Result<(), WriteError> {
    if let Some(bom) = spec.enc.bom() {
        w.write_all(bom).map_err(|e| map_io_error(target, e))?;
    }
    let eol = if spec.crlf { "\r\n" } else { "\n" };
    let mut line = String::new();
    for row in rows {
        line.clear();
        for (i, field) in row.iter().enumerate() {
            if i > 0 {
                line.push(spec.delim);
            }
            escape_field(&mut line, field, spec.delim);
        }
        // 换行符也要走同一个编码器：UTF-16 下 `\n` 是 2 字节，不能直接拼 ASCII。
        line.push_str(eol);
        let bytes = spec.enc.encode(&line)?;
        w.write_all(&bytes).map_err(|e| map_io_error(target, e))?;
    }
    Ok(())
}

pub(crate) fn escape_field(out: &mut String, field: &str, delim: char) {
    let needs_quote = field
        .chars()
        .any(|c| c == delim || c == '"' || c == '\n' || c == '\r');
    if !needs_quote {
        out.push_str(field);
        return;
    }
    out.push('"');
    for c in field.chars() {
        if c == '"' {
            out.push('"');
        }
        out.push(c);
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_only_when_needed() {
        let mut s = String::new();
        escape_field(&mut s, "abc", ',');
        assert_eq!(s, "abc");

        s.clear();
        escape_field(&mut s, "a,b", ',');
        assert_eq!(s, "\"a,b\"");

        s.clear();
        escape_field(&mut s, "他说\"好\"", ',');
        assert_eq!(s, "\"他说\"\"好\"\"\"");

        s.clear();
        escape_field(&mut s, "多\n行", ',');
        assert_eq!(s, "\"多\n行\"");
    }

    #[test]
    fn gbk_refuses_unencodable() {
        assert!(TextEnc::Gbk.encode("北京").is_ok());
        // emoji 不在 GBK 中，必须拒绝而不是写 '?'
        assert!(TextEnc::Gbk.encode("🙂").is_err());
    }

    #[test]
    fn utf16_lines_include_eol_in_the_same_encoding() {
        let spec = Spec {
            enc: TextEnc::Utf16Le,
            delim: ',',
            crlf: true,
        };
        let mut out = Vec::new();
        write_all(
            &mut out,
            &spec,
            &[vec!["a".into(), "b".into()]],
            Path::new("x.csv"),
        )
        .unwrap();
        assert_eq!(&out[..2], &[0xFF, 0xFE], "UTF-16LE 应有 BOM");
        let expected: Vec<u8> = "a,b\r\n"
            .encode_utf16()
            .flat_map(|u| u.to_le_bytes())
            .collect();
        assert_eq!(&out[2..], &expected[..], "换行也要按 UTF-16 编码");
    }

    #[test]
    fn encoding_names_roundtrip() {
        for (name, enc) in [
            ("UTF-8", TextEnc::Utf8),
            ("UTF-8 BOM", TextEnc::Utf8Bom),
            ("GBK", TextEnc::Gbk),
            ("UTF-16LE", TextEnc::Utf16Le),
            ("UTF-16BE", TextEnc::Utf16Be),
            ("Latin-1", TextEnc::Latin1),
        ] {
            assert_eq!(TextEnc::from_name(name), Some(enc));
        }
    }
}
