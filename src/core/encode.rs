//! 文本编码：识别、显示名、按记录解码。
//!
//! 识别顺序：BOM → UTF-16 无 BOM 的零字节特征 → 合法 UTF-8 → GBK → Latin-1。
//!
//! 已知缺陷（暂不修）：无 BOM 且非 ASCII 为主的 UTF-16（例如纯中文、没有
//! 分隔符/换行/数字可借零字节特征）可能被判成 GBK。
//! Latin-1 用 windows-1252 解码（浏览器语义的 Latin-1 超集，能解出全部字节，
//! 不会出现替换符）。GBK 解码器同时覆盖 GB18030 的四字节序列。

use std::borrow::Cow;

use encoding_rs::{GBK, UTF_16BE, UTF_16LE, WINDOWS_1252};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Enc {
    Utf8,
    Utf8Bom,
    Gbk,
    Utf16Le,
    Utf16Be,
    Latin1,
}

const ALL: [Enc; 6] = [
    Enc::Utf8,
    Enc::Utf8Bom,
    Enc::Gbk,
    Enc::Utf16Le,
    Enc::Utf16Be,
    Enc::Latin1,
];

impl Enc {
    /// UI 下拉框用的固定顺序。
    pub fn all() -> &'static [Enc] {
        &ALL
    }

    pub fn name(self) -> &'static str {
        match self {
            Enc::Utf8 => "UTF-8",
            Enc::Utf8Bom => "UTF-8 BOM",
            Enc::Gbk => "GBK",
            Enc::Utf16Le => "UTF-16LE",
            Enc::Utf16Be => "UTF-16BE",
            Enc::Latin1 => "Latin-1",
        }
    }

    /// 从显示名反查，供 CLI / 配置文件使用。大小写不敏感。
    pub fn from_name(name: &str) -> Option<Enc> {
        let n = name.trim().to_ascii_lowercase();
        Some(match n.as_str() {
            "utf-8" | "utf8" => Enc::Utf8,
            "utf-8 bom" | "utf-8-bom" | "utf8bom" | "utf-8bom" => Enc::Utf8Bom,
            "gbk" | "gb18030" => Enc::Gbk,
            "utf-16le" | "utf-16-le" | "utf16le" => Enc::Utf16Le,
            "utf-16be" | "utf-16-be" | "utf16be" => Enc::Utf16Be,
            "latin-1" | "latin1" | "iso-8859-1" | "windows-1252" => Enc::Latin1,
            _ => return None,
        })
    }

    pub fn is_utf16(self) -> bool {
        matches!(self, Enc::Utf16Le | Enc::Utf16Be)
    }
}

/// 自动识别编码。对空输入返回 UTF-8。
pub fn detect(bytes: &[u8]) -> Enc {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return Enc::Utf8Bom;
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        return Enc::Utf16Le;
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        return Enc::Utf16Be;
    }

    let head = &bytes[..bytes.len().min(64 * 1024)];

    let stats = utf8_stats(head);
    let utf8_ok = stats.invalid == 0;
    if let Some(e) = utf16_hint(head, utf8_ok) {
        return e;
    }
    if utf8_ok {
        return Enc::Utf8;
    }
    // 只有少数坏字节的 UTF-8 仍按 UTF-8 lossy 解码（坏字节显示成 �），
    // 不能因为一个坏字节就把整表判成 Latin-1 导致中文全乱。
    // 但 GBK 文件里 ASCII 占比高时，合法 UTF-8 部分往往也是 ASCII，
    // 少量“合法”高字节只是 GBK 字节偶然凑出的非中文符号；因此要求
    // 合法部分里确实有中文，且中文占合法非 ASCII 字符的多数，才走 lossy。
    let total = stats.valid + stats.invalid;
    if total > 0
        && stats.valid * 10 >= total * 9
        && stats.cjk >= 2
        && stats.cjk * 2 >= stats.nonascii
    {
        return Enc::Utf8;
    }
    if gbk_looks_valid(head) {
        Enc::Gbk
    } else {
        Enc::Latin1
    }
}

struct Utf8Stats {
    valid: usize,
    invalid: usize,
    /// 合法部分里 U+0080 以上的字符数。
    nonascii: usize,
    /// 合法部分里中日韩字符数（含假名、谚文）。
    cjk: usize,
}

/// 统计前缀里的合法 / 非法 UTF-8 字节；结尾被截断的多字节字符算合法。
fn utf8_stats(head: &[u8]) -> Utf8Stats {
    let mut pos = 0usize;
    let mut stats = Utf8Stats {
        valid: 0,
        invalid: 0,
        nonascii: 0,
        cjk: 0,
    };
    while pos < head.len() {
        match std::str::from_utf8(&head[pos..]) {
            Ok(s) => {
                stats.valid += head.len() - pos;
                count_chars(s, &mut stats);
                break;
            }
            Err(e) => {
                let good = &head[pos..pos + e.valid_up_to()];
                stats.valid += good.len();
                if let Ok(s) = std::str::from_utf8(good) {
                    count_chars(s, &mut stats);
                }
                match e.error_len() {
                    Some(n) => {
                        stats.invalid += n;
                        pos += e.valid_up_to() + n;
                    }
                    None => {
                        // 取样在字符中间截断，余下字节不当作错误。
                        stats.valid += head.len() - (pos + e.valid_up_to());
                        break;
                    }
                }
            }
        }
    }
    stats
}

fn count_chars(s: &str, stats: &mut Utf8Stats) {
    for c in s.chars() {
        if (c as u32) >= 0x80 {
            stats.nonascii += 1;
            if is_cjk(c) {
                stats.cjk += 1;
            }
        }
    }
}

fn is_cjk(c: char) -> bool {
    let o = c as u32;
    (0x4E00..=0x9FFF).contains(&o)
        || (0x3400..=0x4DBF).contains(&o)
        || (0x20000..=0x2FA1F).contains(&o)
        || (0x3040..=0x30FF).contains(&o)
        || (0xAC00..=0xD7AF).contains(&o)
}

/// 无 BOM 的 UTF-16 靠“一半字节恒为零”判断：ASCII 字符的高字节为零。
///
/// * `utf8_ok` 为真时只接受强证据（≥50% 的奇数位或偶数位为零），避免把带少量
///   NUL 的 UTF-8 脏文件误判成 UTF-16；
/// * 不是合法 UTF-8 时放宽到 ≥6.25% 且至少 4 个零字节，这样中文为主的
///   UTF-16（ASCII 只有分隔符/换行/数字）也能认出来。
fn utf16_hint(head: &[u8], utf8_ok: bool) -> Option<Enc> {
    let n = head.len() & !1;
    if n < 16 {
        return None;
    }
    let pairs = n / 2;
    let (mut zero_even, mut zero_odd) = (0usize, 0usize);
    for i in (0..n).step_by(2) {
        if head[i] == 0 {
            zero_even += 1;
        }
        if head[i + 1] == 0 {
            zero_odd += 1;
        }
    }
    let (odd_ok, even_ok) = if utf8_ok {
        (
            zero_odd * 2 > pairs && zero_even * 8 < pairs,
            zero_even * 2 > pairs && zero_odd * 8 < pairs,
        )
    } else {
        (
            zero_odd >= 4 && zero_odd * 16 >= pairs && zero_even * 16 < pairs,
            zero_even >= 4 && zero_even * 16 >= pairs && zero_odd * 16 < pairs,
        )
    };
    if odd_ok {
        return Some(Enc::Utf16Le);
    }
    if even_ok {
        return Some(Enc::Utf16Be);
    }
    None
}

/// GBK 解码整段无替换符才算 GBK；截断取样的最后一个多字节字符不算错误。
fn gbk_looks_valid(head: &[u8]) -> bool {
    for trim in 0..=3usize {
        if head.len() <= trim {
            continue;
        }
        let part = &head[..head.len() - trim];
        let (_, _, had_errors) = GBK.decode(part);
        if !had_errors {
            return true;
        }
    }
    false
}

/// 解码单条记录（UTF-16 记录在打开时已整体转成 UTF-8，这里按 UTF-8 处理）。
pub fn decode_record(enc: Enc, bytes: &[u8]) -> Cow<'_, str> {
    match enc {
        Enc::Gbk => GBK.decode(bytes).0,
        Enc::Latin1 => WINDOWS_1252.decode(bytes).0,
        Enc::Utf8 | Enc::Utf8Bom | Enc::Utf16Le | Enc::Utf16Be => String::from_utf8_lossy(bytes),
    }
}

/// 把整份 UTF-16 文件转成 UTF-8 字节。非法代理项变替换符，不 panic。
pub fn decode_utf16_to_utf8(enc: Enc, bytes: &[u8]) -> Vec<u8> {
    let (cow, _, _) = match enc {
        Enc::Utf16Le => UTF_16LE.decode(bytes),
        Enc::Utf16Be => UTF_16BE.decode(bytes),
        _ => return bytes.to_vec(),
    };
    let mut s = cow.into_owned();
    if s.starts_with('\u{feff}') {
        s.remove(0);
    }
    s.into_bytes()
}
