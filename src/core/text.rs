//! 文本扫描：分隔符识别、引号感知的记录边界、字段切分。
//!
//! 记录边界是 REQ-033 的关键：引号内的 `\n` / `\r` 不是记录边界。
//! `Doc` 的 `offsets` 存的是**记录**起点（按字节），不是物理行起点。

use crate::core::encode::{decode_record, Enc};

/// 一条记录的扫描结果。
pub struct RecordScan {
    /// 每条记录的起始字节偏移（含末尾空记录，最后一个换行后不再压入新记录）。
    pub offsets: Vec<u64>,
    /// 有效记录数：末尾空行已从行数里剔除，但 `offsets` 保留原值，
    /// 这样上一条记录仍能在正确的换行处截断。
    pub nrows: usize,
    /// 全文件最大字段数（列数）。
    pub max_fields: usize,
}

/// 单遍扫描记录起点，同时统计最大字段数。
///
/// 引号只在该字段开头（文件开头、分隔符之后）才进入引用状态，符合 CSV 语义；
/// 引用状态里连续两个 `"` 是转义。未闭合的引号一路吃到文件尾，不报错、不 panic。
/// `\r\n`、`\n`、单独的 `\r` 都算记录结束。
pub fn scan_records(bytes: &[u8], delim: u8) -> RecordScan {
    let mut offsets: Vec<u64> = Vec::new();
    if bytes.is_empty() {
        return RecordScan {
            offsets,
            nrows: 0,
            max_fields: 0,
        };
    }

    offsets.push(0);
    let mut max_fields = 1usize;
    let mut fields = 1usize;
    let mut at_field_start = true;
    let mut in_quotes = false;
    let mut i = 0usize;

    while i < bytes.len() {
        let b = bytes[i];

        if in_quotes {
            if b == b'"' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'"' {
                    // 双写引号转义，仍在引用内。
                    i += 2;
                    continue;
                }
                in_quotes = false;
                at_field_start = false;
                i += 1;
                continue;
            }
            // 引号内的一切（包括换行）都属于该字段。
            i += 1;
            continue;
        }

        match b {
            b'"' if at_field_start => {
                in_quotes = true;
                at_field_start = false;
                i += 1;
            }
            _ if b == delim => {
                fields += 1;
                at_field_start = true;
                i += 1;
            }
            b'\n' => {
                if fields > max_fields {
                    max_fields = fields;
                }
                fields = 1;
                at_field_start = true;
                i += 1;
                if i < bytes.len() {
                    offsets.push(i as u64);
                }
            }
            b'\r' => {
                if fields > max_fields {
                    max_fields = fields;
                }
                fields = 1;
                at_field_start = true;
                i += 1;
                if i < bytes.len() && bytes[i] == b'\n' {
                    i += 1;
                }
                if i < bytes.len() {
                    offsets.push(i as u64);
                }
            }
            _ => {
                at_field_start = false;
                i += 1;
            }
        }
    }

    if fields > max_fields {
        max_fields = fields;
    }

    // 末尾空行不显示成多余行（REQ-021）。只从尾部删，中间空行保留。
    let mut nrows = offsets.len();
    while nrows > 0 {
        let start = offsets[nrows - 1] as usize;
        let end = if nrows < offsets.len() {
            offsets[nrows] as usize
        } else {
            bytes.len()
        };
        let mut content_end = end;
        while content_end > start && matches!(bytes[content_end - 1], b'\n' | b'\r') {
            content_end -= 1;
        }
        if content_end > start {
            break;
        }
        nrows -= 1;
    }

    if nrows == 0 {
        max_fields = 0;
    }

    RecordScan {
        offsets,
        nrows,
        max_fields,
    }
}

/// 按 CSV 语义切分一条记录。
/// `"a,b"` → 一个字段；`""` → 转义成一个 `"`；引号内换行保留；引用外的引号按普通字符。
pub fn split_record(s: &str, delim: char) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut at_field_start = true;
    let mut in_quotes = false;
    let mut chars = s.chars().peekable();

    while let Some(c) = chars.next() {
        if in_quotes {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    cur.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                cur.push(c);
            }
        } else if c == delim {
            out.push(std::mem::take(&mut cur));
            at_field_start = true;
        } else if c == '"' && at_field_start {
            in_quotes = true;
            at_field_start = false;
        } else {
            cur.push(c);
            at_field_start = false;
        }
    }

    out.push(cur);
    out
}

/// 取文件开头一段解码后的文本，用于分隔符识别。
pub fn head_string(enc: Enc, text_is_utf8: bool, bytes: &[u8]) -> String {
    let end = bytes.len().min(64 * 1024);
    let part = &bytes[..end];
    if text_is_utf8 {
        String::from_utf8_lossy(part).into_owned()
    } else {
        decode_record(enc, part).into_owned()
    }
}

/// 识别 `,` `;` Tab `|`，引用内的分隔符不计数；平票时优先逗号。
pub fn detect_delimiter(text: &str) -> char {
    const CANDS: [char; 4] = [',', ';', '\t', '|'];

    let mut counts = [0usize; 4];
    let mut in_quotes = false;
    let mut chars = text.chars().peekable();

    while let Some(c) = chars.next() {
        if c == '"' {
            if in_quotes && chars.peek() == Some(&'"') {
                chars.next();
            } else {
                in_quotes = !in_quotes;
            }
            continue;
        }
        if in_quotes {
            continue;
        }
        if c == '\n' || c == '\r' {
            break;
        }
        for (k, d) in CANDS.iter().enumerate() {
            if c == *d {
                counts[k] += 1;
            }
        }
    }

    let mut best = (',', 0usize);
    for (k, &d) in CANDS.iter().enumerate() {
        if counts[k] > best.1 {
            best = (d, counts[k]);
        }
    }
    best.0
}
