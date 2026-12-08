//! xlsx 写回：用 calamine 只读原文件（取类型 + number_format），
//! 用 rust_xlsxwriter 生成新文件。
//!
//! REQ-067 保留项：
//! - 值：未改的格子原值，改过的格子新值；
//! - sheet 名称与顺序：按原顺序重建，不合并、不重排；
//! - 单元格类型：文本 / 数字 / 布尔 / 日期；文本 `007` 仍写字符串；
//! - 日期 number_format：沿用原样式里的格式码，没有则给 `yyyy-mm-dd`。
//!
//! 明确丢失（REQ-067 要求保存前告知用户）：样式、公式（写缓存值）、图表、合并单元格。

use std::collections::HashMap;
use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use calamine::{Data, Reader, StyleRange, Xlsx};
use rust_xlsxwriter::{ExcelDateTime, Format, Workbook, Worksheet};

use super::{col_name, WriteError};

pub(crate) struct SourceSheet {
    pub name: String,
    pub cells: HashMap<(u32, u32), Cell>,
    /// 最后一个有内容的行之后的行号（0 基，等于行数）
    pub last_content_row: u32,
}

#[derive(Debug, Clone)]
pub(crate) enum Cell {
    Blank,
    Text(String),
    Number {
        value: f64,
        format: Option<String>,
    },
    Bool(bool),
    DateTime {
        /// 原始 Excel 序列号（已归一到 1900 日期系统）
        serial: f64,
        format: Option<String>,
        duration: bool,
    },
    Error(String),
}

pub(crate) struct Build {
    pub bytes: Vec<u8>,
    /// 保存后每张 sheet 的基准行数（含新追加的行）
    pub base_rows: Vec<usize>,
    pub rows_written: usize,
    /// 需要告知用户的降级（日期格输入无法识别、按文本保存）
    pub warnings: Vec<String>,
}

pub(crate) fn load(path: &Path) -> Result<Vec<SourceSheet>, WriteError> {
    let file = File::open(path).map_err(|e| {
        WriteError::Permission(format!(
            "无法读取 {} 进行保存：{e}。请检查文件是否被占用；原文件未被修改",
            path.display()
        ))
    })?;
    let mut wb: Xlsx<BufReader<File>> = Xlsx::new(BufReader::new(file)).map_err(|e| {
        WriteError::WriteFailed(format!("无法解析 {}：{e}。原文件未被修改", path.display()))
    })?;
    let is_1904 = wb.has_1904_epoch();
    let names = wb.sheet_names();
    let mut sheets = Vec::with_capacity(names.len());

    for name in names {
        let styles = wb.worksheet_style(&name).ok();
        let range = wb.worksheet_range(&name).map_err(|e| {
            WriteError::WriteFailed(format!("读取工作表「{name}」失败：{e}。原文件未被修改"))
        })?;
        let start = range.start().unwrap_or((0, 0));
        let (height, width) = range.get_size();
        let mut cells = HashMap::new();
        let mut last_content_row = 0u32;

        for r in 0..height {
            for c in 0..width {
                let Some(value) = range.get((r, c)) else {
                    continue;
                };
                let abs = (start.0 + r as u32, start.1 + c as u32);
                let format = number_format(styles.as_ref(), abs);
                if let Some(cell) = convert(value, format, is_1904) {
                    last_content_row = last_content_row.max(abs.0 + 1);
                    cells.insert(abs, cell);
                }
            }
        }
        sheets.push(SourceSheet {
            name,
            cells,
            last_content_row,
        });
    }
    Ok(sheets)
}

fn number_format(styles: Option<&StyleRange>, pos: (u32, u32)) -> Option<String> {
    let style = styles?.get(pos)?;
    let nf = style.number_format.as_ref()?;
    if nf.format_code.is_empty() || nf.format_code == "General" {
        return None;
    }
    Some(nf.format_code.clone())
}

fn convert(value: &Data, format: Option<String>, is_1904: bool) -> Option<Cell> {
    match value {
        Data::Empty => None,
        Data::String(s) => {
            if s.is_empty() {
                None
            } else {
                Some(Cell::Text(s.clone()))
            }
        }
        Data::Int(i) => Some(Cell::Number {
            value: *i as f64,
            format,
        }),
        Data::Float(f) => {
            if f.is_finite() {
                Some(Cell::Number { value: *f, format })
            } else {
                Some(Cell::Text(f.to_string()))
            }
        }
        Data::Bool(b) => Some(Cell::Bool(*b)),
        Data::DateTime(dt) => {
            // rust_xlsxwriter 固定写 1900 日期系统；1904 文件需要 +1462 天。
            let serial = if is_1904 {
                dt.as_f64() + 1462.0
            } else {
                dt.as_f64()
            };
            Some(Cell::DateTime {
                serial,
                format,
                duration: dt.is_duration(),
            })
        }
        Data::DateTimeIso(s) | Data::DurationIso(s) => Some(Cell::Text(s.clone())),
        Data::Error(e) => Some(Cell::Error(e.to_string())),
    }
}

pub(crate) fn build(session: &super::EditSession) -> Result<Build, WriteError> {
    let sheets = load(&session.path)?;
    let mut wb = Workbook::new();
    let mut formats: HashMap<String, Format> = HashMap::new();
    let mut base_rows = vec![0usize; sheets.len().max(1)];
    let mut rows_written = 0usize;
    let mut warnings: Vec<String> = Vec::new();

    for (si, sheet) in sheets.iter().enumerate() {
        let appended: &[Vec<String>] = session.appended.get(si).map(Vec::as_slice).unwrap_or(&[]);
        let overlay_base = session.base_rows.get(si).copied().unwrap_or(0);
        // 追加行写在最后一个有内容的行之后（REQ-066）。
        let append_start = overlay_base.max(sheet.last_content_row as usize);
        base_rows[si] = append_start + appended.len();

        let ws = wb.add_worksheet();
        ws.set_name(sheet.name.as_str()).map_err(|e| {
            WriteError::WriteFailed(format!("工作表名「{}」无法写回：{e}", sheet.name))
        })?;

        // 原有单元格（含改动）
        for (&(r, c), cell) in &sheet.cells {
            let effective = match session.edits.get(&(si, r as usize, c as usize)) {
                Some(new_value) => {
                    let (effective, date_fallback) = edited_cell(Some(cell), new_value.clone());
                    if date_fallback {
                        // 不许静默降级：日期格识别不了就明确告知用户（REQ-067）。
                        warnings.push(format!(
                            "{} 原本是日期，输入的「{}」无法识别，已按文本保存",
                            cell_ref(r, c),
                            new_value
                        ));
                    }
                    effective
                }
                None => cell.clone(),
            };
            write_cell(ws, r, c, &effective, &mut formats)?;
        }

        // 改在空白格上的编辑（原文件里没有这个格子）
        for (&(es, er, ec), value) in &session.edits {
            if es != si || er >= append_start {
                continue;
            }
            if sheet.cells.contains_key(&(er as u32, ec as u32)) {
                continue;
            }
            let (effective, _) = edited_cell(None, value.clone());
            write_cell(ws, er as u32, ec as u32, &effective, &mut formats)?;
        }

        // 追加行（字段默认按 Excel 习惯推断类型；前导零 007 保留为文本）
        for (i, fields) in appended.iter().enumerate() {
            let row = append_start + i;
            for (c, field) in fields.iter().enumerate() {
                let logical_row = overlay_base + i;
                let value = session
                    .edits
                    .get(&(si, logical_row, c))
                    .map(String::as_str)
                    .unwrap_or(field.as_str());
                write_cell(ws, row as u32, c as u32, &infer(value), &mut formats)?;
            }
        }

        // 追加行上超出字段数的编辑
        for (&(es, er, ec), value) in &session.edits {
            if es != si || er < overlay_base {
                continue;
            }
            let i = er - overlay_base;
            if i >= appended.len() || ec < appended[i].len() {
                continue;
            }
            write_cell(
                ws,
                (append_start + i) as u32,
                ec as u32,
                &infer(value),
                &mut formats,
            )?;
        }

        if si == session.sheet {
            rows_written = base_rows[si];
        }
    }

    let bytes = wb
        .save_to_buffer()
        .map_err(|e| WriteError::WriteFailed(format!("生成 xlsx 失败：{e}。原文件未被修改")))?;
    Ok(Build {
        bytes,
        base_rows,
        rows_written,
        warnings,
    })
}

/// 返回 `(写回的单元格, 是否是日期格无法识别而按文本保存)`。
fn edited_cell(original: Option<&Cell>, value: String) -> (Cell, bool) {
    if value.is_empty() {
        return (Cell::Blank, false);
    }
    match original {
        Some(Cell::Text(_)) | Some(Cell::Error(_)) => (Cell::Text(value), false),
        Some(Cell::Number { format, .. }) => match parse_number(&value) {
            Some(n) => (
                Cell::Number {
                    value: n,
                    format: format.clone(),
                },
                false,
            ),
            None => (Cell::Text(value), false),
        },
        Some(Cell::Bool(_)) => match parse_bool(&value) {
            Some(b) => (Cell::Bool(b), false),
            None => (Cell::Text(value), false),
        },
        Some(Cell::DateTime {
            format, duration, ..
        }) => {
            // 1) 原格是日期：先按原格式尝试序列号；
            if let Some(serial) = parse_number(&value) {
                return (
                    Cell::DateTime {
                        serial,
                        format: format.clone(),
                        duration: *duration,
                    },
                    false,
                );
            }
            // 2) 再解析 "YYYY-MM-DD" / "YYYY/M/D" / "YYYY-MM-DD HH:MM:SS"，
            //    成功则保留原 number_format（REQ-067）。
            let parsed = if *duration {
                parse_duration_text(&value)
            } else {
                parse_datetime_text(&value)
            };
            match parsed {
                Some(serial) => (
                    Cell::DateTime {
                        serial,
                        format: format.clone(),
                        duration: *duration,
                    },
                    false,
                ),
                // 3) 都不成才退文本，调用方必须把 warning 带回 SaveReport。
                None => (Cell::Text(value), true),
            }
        }
        Some(Cell::Blank) | None => (infer(&value), false),
    }
}

fn cell_ref(row: u32, col: u32) -> String {
    format!("{}{}", col_name(col as usize), row + 1)
}

/// 解析 UI 编辑框里的日期文本（core 的显示值是 `2026-01-08` /
/// `2026-01-08 13:45:20`，也接受 `2026/1/8`、`2026.1.8`）。
fn parse_datetime_text(input: &str) -> Option<f64> {
    let text = input.trim();
    if text.is_empty() {
        return None;
    }

    let mut split = text.splitn(2, [' ', 'T']);
    let date_part = split.next()?;
    let time_part = split
        .next()
        .map(|s| s.trim().trim_end_matches(['Z', 'z']))
        .filter(|s| !s.is_empty());

    // 纯时间（`13:45:20`）也按时间写回，保留原格式。
    if date_part.contains(':') {
        if time_part.is_some() {
            return None;
        }
        let (h, m, s) = parse_clock(date_part)?;
        return ExcelDateTime::from_hms(h, m, s)
            .ok()
            .map(|dt| dt.to_excel());
    }

    let parts: Vec<&str> = date_part.split(['-', '/', '.']).collect();
    if parts.len() != 3 {
        return None;
    }
    let year: u16 = parts[0].parse().ok()?;
    let month: u8 = parts[1].parse().ok()?;
    let day: u8 = parts[2].parse().ok()?;
    let mut dt = ExcelDateTime::from_ymd(year, month, day).ok()?;
    if let Some(tp) = time_part {
        let (h, m, s) = parse_clock(tp)?;
        dt = dt.and_hms(h, m, s).ok()?;
    }
    Some(dt.to_excel())
}

/// `HH:MM` / `HH:MM:SS` / `HH:MM:SS.mmm`。
fn parse_clock(s: &str) -> Option<(u16, u8, f64)> {
    let parts: Vec<&str> = s.trim().split(':').collect();
    if !(2..=3).contains(&parts.len()) {
        return None;
    }
    let hour: u16 = parts[0].parse().ok()?;
    let min: u8 = parts[1].parse().ok()?;
    let sec: f64 = if parts.len() == 3 {
        parts[2].parse().ok()?
    } else {
        0.0
    };
    Some((hour, min, sec))
}

/// 时长格（原格式如 `[h]:mm:ss`）的文本：`H:MM:SS`，小时可以超过 24。
fn parse_duration_text(input: &str) -> Option<f64> {
    let text = input.trim();
    let (sign, rest) = match text.strip_prefix('-') {
        Some(r) => (-1.0, r),
        None => (1.0, text),
    };
    let parts: Vec<&str> = rest.split(':').collect();
    if !(2..=3).contains(&parts.len()) {
        return None;
    }
    let hour: f64 = parts[0].parse().ok()?;
    let min: f64 = parts[1].parse().ok()?;
    let sec: f64 = if parts.len() == 3 {
        parts[2].parse().ok()?
    } else {
        0.0
    };
    if !hour.is_finite() || !(0.0..60.0).contains(&min) || !(0.0..60.0).contains(&sec) {
        return None;
    }
    Some(sign * (hour * 3600.0 + min * 60.0 + sec) / 86_400.0)
}

/// 空单元格 / 追加行里输入的值：像 Excel 一样能认成数字/布尔的就按对应类型，
/// 但 `007` 这种前导零按文本保留（REQ-067）。
fn infer(value: &str) -> Cell {
    if value.is_empty() {
        return Cell::Blank;
    }
    let trimmed = value.trim();
    if trimmed.eq_ignore_ascii_case("true") {
        return Cell::Bool(true);
    }
    if trimmed.eq_ignore_ascii_case("false") {
        return Cell::Bool(false);
    }
    if let Some(n) = parse_number(trimmed) {
        if !has_leading_zero(trimmed) {
            return Cell::Number {
                value: n,
                format: None,
            };
        }
    }
    Cell::Text(value.to_string())
}

fn parse_number(s: &str) -> Option<f64> {
    let n = s.parse::<f64>().ok()?;
    n.is_finite().then_some(n)
}

fn parse_bool(s: &str) -> Option<bool> {
    if s.eq_ignore_ascii_case("true") || s == "1" {
        return Some(true);
    }
    if s.eq_ignore_ascii_case("false") || s == "0" {
        return Some(false);
    }
    None
}

fn has_leading_zero(s: &str) -> bool {
    let t = s.strip_prefix(['+', '-']).unwrap_or(s);
    t.len() > 1
        && t.starts_with('0')
        && !t.starts_with("0.")
        && !t.starts_with("0e")
        && !t.starts_with("0E")
}

fn write_cell(
    ws: &mut Worksheet,
    row: u32,
    col: u32,
    cell: &Cell,
    formats: &mut HashMap<String, Format>,
) -> Result<(), WriteError> {
    if row >= 1_048_576 || col >= 16_384 {
        return Err(WriteError::WriteFailed(format!(
            "单元格地址 {}{} 超出 Excel 上限（1,048,576 行 × 16,384 列）",
            col_name(col as usize),
            row + 1
        )));
    }
    let (r, c) = (row, col as u16);
    match cell {
        Cell::Blank => Ok(()),
        Cell::Text(s) => {
            if s.is_empty() {
                return Ok(());
            }
            ws.write_string(r, c, s).map(|_| ()).map_err(map_write)
        }
        Cell::Bool(b) => ws.write_boolean(r, c, *b).map(|_| ()).map_err(map_write),
        Cell::Number { value, format } => {
            if let Some(code) = format.as_deref().filter(|c| *c != "General") {
                let f = cached_format(formats, code);
                ws.write_number_with_format(r, c, *value, f)
                    .map(|_| ())
                    .map_err(map_write)
            } else {
                ws.write_number(r, c, *value).map(|_| ()).map_err(map_write)
            }
        }
        Cell::DateTime {
            serial,
            format,
            duration,
        } => {
            let code = format.clone().unwrap_or_else(|| {
                if *duration {
                    "[h]:mm:ss".to_string()
                } else if serial.fract() != 0.0 {
                    "yyyy-mm-dd hh:mm:ss".to_string()
                } else {
                    "yyyy-mm-dd".to_string()
                }
            });
            if *duration {
                // 时长本质是数字 + 时长格式；用 number 写，避免当成日期。
                let f = cached_format(formats, &code);
                return ws
                    .write_number_with_format(r, c, *serial, f)
                    .map(|_| ())
                    .map_err(map_write);
            }
            match ExcelDateTime::from_serial_datetime(*serial) {
                Ok(dt) => {
                    let f = cached_format(formats, &code);
                    ws.write_datetime_with_format(r, c, dt, f)
                        .map(|_| ())
                        .map_err(map_write)
                }
                Err(_) => {
                    // 序列号超出日期范围时至少保留数字 + 原格式。
                    let f = cached_format(formats, &code);
                    ws.write_number_with_format(r, c, *serial, f)
                        .map(|_| ())
                        .map_err(map_write)
                }
            }
        }
        Cell::Error(text) => ws.write_string(r, c, text).map(|_| ()).map_err(map_write),
    }
}

fn cached_format<'a>(formats: &'a mut HashMap<String, Format>, code: &str) -> &'a Format {
    formats
        .entry(code.to_string())
        .or_insert_with(|| Format::new().set_num_format(code))
}

fn map_write(e: rust_xlsxwriter::XlsxError) -> WriteError {
    WriteError::WriteFailed(format!("写入 xlsx 失败：{e}。原文件未被修改"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leading_zero_stays_text() {
        assert!(matches!(infer("007"), Cell::Text(s) if s == "007"));
        assert!(matches!(infer("0.5"), Cell::Number { .. }));
        assert!(matches!(infer("42"), Cell::Number { .. }));
        assert!(matches!(infer("TRUE"), Cell::Bool(true)));
        assert!(matches!(infer("北京"), Cell::Text(_)));
    }

    #[test]
    fn edited_number_keeps_number_type() {
        let original = Cell::Number {
            value: 1.0,
            format: None,
        };
        assert!(matches!(
            edited_cell(Some(&original), "2.5".into()).0,
            Cell::Number { .. }
        ));
        assert!(matches!(
            edited_cell(Some(&original), "abc".into()).0,
            Cell::Text(_)
        ));
    }

    #[test]
    fn date_text_parses_to_serial_and_keeps_format() {
        let format = Some("yyyy-mm-dd".to_string());
        let original = Cell::DateTime {
            serial: 46_030.0,
            format: format.clone(),
            duration: false,
        };
        for text in ["2026-01-09", "2026/1/9", "2026.1.9"] {
            let (cell, fallback) = edited_cell(Some(&original), text.into());
            assert!(!fallback, "{text} 应识别为日期");
            match cell {
                Cell::DateTime {
                    serial,
                    format: f,
                    duration,
                } => {
                    assert_eq!(serial, 46_031.0, "{text} 的序列号");
                    assert_eq!(f, format, "number_format 必须保留");
                    assert!(!duration);
                }
                other => panic!("{text} 应解析为 DateTime，实际 {other:?}"),
            }
        }

        let (cell, fallback) = edited_cell(Some(&original), "2026-01-09 13:45:20".into());
        assert!(!fallback);
        match cell {
            Cell::DateTime { serial, .. } => {
                let expected = 46_031.0 + (13.0 * 3600.0 + 45.0 * 60.0 + 20.0) / 86_400.0;
                assert!((serial - expected).abs() < 1e-9);
            }
            other => panic!("日期时间应解析为 DateTime，实际 {other:?}"),
        }

        // 无法识别：退文本，并标记需要 warning（不许静默降级）
        let (cell, fallback) = edited_cell(Some(&original), "明天".into());
        assert!(fallback);
        assert!(matches!(cell, Cell::Text(s) if s == "明天"));
    }

    #[test]
    fn duration_text_parses_hours_over_24() {
        let original = Cell::DateTime {
            serial: 1.0,
            format: Some("[h]:mm:ss".into()),
            duration: true,
        };
        let (cell, fallback) = edited_cell(Some(&original), "26:30:00".into());
        assert!(!fallback);
        match cell {
            Cell::DateTime {
                serial, duration, ..
            } => {
                assert!(duration);
                assert!((serial - (26.0 * 3600.0 + 30.0 * 60.0) / 86_400.0).abs() < 1e-9);
            }
            other => panic!("时长应解析为 DateTime，实际 {other:?}"),
        }
    }

    #[test]
    fn edited_text_keeps_text_type() {
        let original = Cell::Text("007".into());
        assert!(matches!(
            edited_cell(Some(&original), "008".into()).0,
            Cell::Text(s) if s == "008"
        ));
        // 清空 = 删除该格
        assert!(matches!(
            edited_cell(Some(&original), String::new()).0,
            Cell::Blank
        ));
    }
}
