//! `Ctrl+G` 跳转（REQ-044）的纯逻辑。
//!
//! 与 egui 无关，方便单测：输入 → 目标行/列下标（0-based），失败给中文提示。
//! 行号、列号对用户一律是 1-based。

/// 解析行号输入，返回 0-based 的**显示行**下标。
///
/// `total_rows` 是表格里的数据行数（不含表头）。越界（0、超过总数）不跳转。
pub fn parse_row_jump(input: &str, total_rows: usize) -> Result<usize, String> {
    let s = input.trim();
    if s.is_empty() {
        return Err("请输入行号".to_string());
    }
    if total_rows == 0 {
        return Err("本文件没有数据行".to_string());
    }
    let n: usize = s
        .parse()
        .map_err(|_| format!("「{s}」不是有效行号，请输入 1 到 {total_rows} 之间的整数"))?;
    if n == 0 {
        return Err("行号从 1 开始，不能为 0".to_string());
    }
    if n > total_rows {
        return Err(format!("行号超出范围：本文件共 {total_rows} 行"));
    }
    Ok(n - 1)
}

/// 解析列输入：可以是列号（`1`、`列1`）或列名（表头文字，忽略大小写）。
///
/// 返回 0-based 列下标。找不到或越界时给中文提示。
pub fn parse_col_jump(input: &str, titles: &[String]) -> Result<usize, String> {
    let s = input.trim();
    if s.is_empty() {
        return Err("请输入列名或列号".to_string());
    }
    let total = titles.len();
    if total == 0 {
        return Err("本文件没有可显示的列".to_string());
    }

    if let Ok(n) = s.parse::<usize>() {
        return check_col_number(n, total);
    }
    // 允许「列3」这种写法
    if let Some(rest) = s.strip_prefix('列') {
        if let Ok(n) = rest.trim().parse::<usize>() {
            return check_col_number(n, total);
        }
    }

    let key = s.to_lowercase();
    titles
        .iter()
        .position(|t| t.trim().to_lowercase() == key)
        .ok_or_else(|| format!("找不到列「{s}」，可输入列名或列号（1 - {total}）"))
}

fn check_col_number(n: usize, total: usize) -> Result<usize, String> {
    if n == 0 {
        return Err("列号从 1 开始，不能为 0".to_string());
    }
    if n > total {
        return Err(format!("列号超出范围：本文件共 {total} 列"));
    }
    Ok(n - 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn titles() -> Vec<String> {
        vec!["名称".into(), "Price".into(), "列3".into()]
    }

    #[test]
    fn 行号合法输入() {
        assert_eq!(parse_row_jump("1", 100), Ok(0));
        assert_eq!(parse_row_jump(" 500000 ", 1_000_000), Ok(499_999));
        assert_eq!(parse_row_jump("100", 100), Ok(99));
    }

    #[test]
    fn 行号越界不跳转() {
        assert!(parse_row_jump("0", 100).is_err());
        assert!(parse_row_jump("101", 100).is_err());
        assert!(parse_row_jump("999999999", 1_000_000).is_err());
        assert!(parse_row_jump("", 100).is_err());
        assert!(parse_row_jump("abc", 100).is_err());
        assert!(parse_row_jump("-1", 100).is_err());
        assert!(parse_row_jump("1", 0).is_err());
        // 提示必须是中文，且不能是空串
        let msg = parse_row_jump("0", 100).unwrap_err();
        assert!(msg.contains("1"), "{msg}");
    }

    #[test]
    fn 列号输入() {
        assert_eq!(parse_col_jump("1", &titles()), Ok(0));
        assert_eq!(parse_col_jump("3", &titles()), Ok(2));
        assert_eq!(parse_col_jump("列2", &titles()), Ok(1));
        assert!(parse_col_jump("0", &titles()).is_err());
        assert!(parse_col_jump("4", &titles()).is_err());
    }

    #[test]
    fn 列名输入() {
        assert_eq!(parse_col_jump("名称", &titles()), Ok(0));
        assert_eq!(parse_col_jump("  名称  ", &titles()), Ok(0));
        // 列名不区分大小写
        assert_eq!(parse_col_jump("price", &titles()), Ok(1));
        assert_eq!(parse_col_jump("PRICE", &titles()), Ok(1));
        // 列名恰好是「列3」时也能命中
        assert_eq!(parse_col_jump("列3", &titles()), Ok(2));
        let err = parse_col_jump("不存在", &titles()).unwrap_err();
        assert!(err.contains("找不到列"), "{err}");
    }

    #[test]
    fn 空列名与空表() {
        assert!(parse_col_jump("", &titles()).is_err());
        assert!(parse_col_jump("1", &[]).is_err());
    }
}
