//! Excel 风格单元格地址：`B7`、`$B$7`、`AA10`。
//!
//! 列字母不区分大小写；行号 1 基（与 Excel 一致），内部转换成 0 基。

use super::{usage_error, CliError};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellAddr {
    /// 0 基行号
    pub row: usize,
    /// 0 基列号（A=0）
    pub col: usize,
}

impl CellAddr {
    /// 解析失败是「参数格式错」，映射退出码 1；越界检查由调用方做（退出码 4）。
    pub fn parse(s: &str) -> Result<CellAddr, CliError> {
        let raw = s.trim();
        if raw.is_empty() {
            return Err(usage_error("--cell 缺少地址，例如 B7=新值"));
        }

        let mut chars = raw.chars().peekable();
        let mut col: usize = 0;
        let mut letters = 0usize;

        // 允许 Excel 的绝对引用写法 $B$7
        if chars.peek() == Some(&'$') {
            chars.next();
        }
        while let Some(&c) = chars.peek() {
            if c == '$' {
                chars.next();
                break;
            }
            if !c.is_ascii_alphabetic() {
                break;
            }
            chars.next();
            let v = (c.to_ascii_uppercase() as u8 - b'A') as usize + 1;
            col = col
                .checked_mul(26)
                .and_then(|x| x.checked_add(v))
                .ok_or_else(|| usage_error(format!("单元格地址列号过大：{s}")))?;
            letters += 1;
        }
        if letters == 0 {
            return Err(usage_error(format!(
                "单元格地址缺少列字母：{s}（示例：B7）"
            )));
        }
        if col == 0 {
            return Err(usage_error(format!("单元格地址列号非法：{s}")));
        }
        col -= 1;

        if chars.peek() == Some(&'$') {
            chars.next();
        }
        let mut digits = String::new();
        for c in chars {
            if !c.is_ascii_digit() {
                return Err(usage_error(format!(
                    "单元格地址格式应为「列字母+行号」，例如 B7：{s}"
                )));
            }
            digits.push(c);
        }
        if digits.is_empty() {
            return Err(usage_error(format!("单元格地址缺少行号：{s}（示例：B7）")));
        }
        let row_1: usize = digits
            .parse()
            .map_err(|_| usage_error(format!("单元格地址行号过大：{s}")))?;
        if row_1 == 0 {
            return Err(usage_error(format!("单元格行号从 1 开始，不能是 0：{s}")));
        }

        Ok(CellAddr {
            row: row_1 - 1,
            col,
        })
    }

    /// 规范写法，例如 `B7`（便于在报告里统一展示）。
    pub fn display(&self) -> String {
        format!("{}{}", col_name(self.col), self.row + 1)
    }
}

/// 0 基列号 → Excel 列字母（0→A, 25→Z, 26→AA）。
pub fn col_name(mut col: usize) -> String {
    let mut buf = Vec::new();
    loop {
        buf.push((b'A' + (col % 26) as u8) as char);
        if col < 26 {
            break;
        }
        col = col / 26 - 1;
    }
    buf.iter().rev().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_basic_cells() {
        let a = CellAddr::parse("B7").unwrap();
        assert_eq!((a.row, a.col), (6, 1));
        assert_eq!(a.display(), "B7");

        let a = CellAddr::parse("a1").unwrap();
        assert_eq!((a.row, a.col), (0, 0));
        assert_eq!(a.display(), "A1");

        let a = CellAddr::parse("$AA$10").unwrap();
        assert_eq!((a.row, a.col), (9, 26));
        assert_eq!(a.display(), "AA10");
    }

    #[test]
    fn rejects_malformed() {
        for bad in ["", "7", "A", "A1B", "A-1", "A0", "A1.5", "$", "1A"] {
            assert!(
                CellAddr::parse(bad).is_err(),
                "本该拒绝的地址被接受了：{bad:?}"
            );
        }
    }

    #[test]
    fn col_names() {
        assert_eq!(col_name(0), "A");
        assert_eq!(col_name(25), "Z");
        assert_eq!(col_name(26), "AA");
        assert_eq!(col_name(701), "ZZ");
        assert_eq!(col_name(702), "AAA");
        for c in [0usize, 1, 25, 26, 51, 52, 701, 702, 16383] {
            let name = col_name(c);
            let parsed = CellAddr::parse(&format!("{name}1")).unwrap();
            assert_eq!(parsed.col, c, "列名往返失败：{name}");
        }
    }
}
