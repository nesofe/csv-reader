//! 七个命令里除 `bench` 外的六个。
//!
//! 只通过 `core::Doc` 取数；编码/sheet 切换与 xlsx 就绪等待已走 core。
//! `set` / `append` 通过 `write::EditSession` 落盘（unmap → save → remap），
//! `SaveReport.warnings` 一律打到 stderr。

use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use super::address::CellAddr;
use super::json::{jarr, jdelim, jstr};
use super::{delim_label, fmt_size, open_doc, usage_error, CliError};
use crate::core::{split_row, Doc, Enc, OpenError};
use crate::write::{EditSession, SaveReport};

const INFO_USAGE: &str = "csv-reader info <文件> [--json]";
const SHEETS_USAGE: &str = "csv-reader sheets <文件> [--json]";
const INSPECT_USAGE: &str =
    "csv-reader inspect <文件> [--rows N] [--cols N] [--sheet 名称] [--encoding 编码] [--json]";
const SET_USAGE: &str = "csv-reader set <文件> --cell B7=值 [--dry-run]";
const APPEND_USAGE: &str = "csv-reader append <文件> --row \"a,b,c\"";

/// 解析「一个文件 + 可选 --json」。
fn parse_file_opt_json(args: &[String], usage: &str) -> Result<(String, bool), CliError> {
    let mut file: Option<String> = None;
    let mut json = false;
    for a in args {
        if a == "--json" {
            json = true;
        } else if a.starts_with("--") {
            return Err(usage_error(format!("未知参数：{a}\n用法：{usage}")));
        } else if file.is_some() {
            return Err(usage_error(format!("多余参数：{a}\n用法：{usage}")));
        } else {
            file = Some(a.clone());
        }
    }
    let file = file.ok_or_else(|| usage_error(format!("缺少文件路径。用法：{usage}")))?;
    Ok((file, json))
}

pub fn info(args: &[String]) -> Result<(), CliError> {
    let (path, json) = parse_file_opt_json(args, INFO_USAGE)?;
    let d = open_doc(&path)?;
    let size = d.file_size();

    if json {
        println!(
            "{{\"file\":{},\"size_bytes\":{},\"encoding\":{},\"delimiter\":{},\"rows\":{},\"cols\":{},\"sheet_count\":{},\"read_only\":{}}}",
            jstr(&d.path().to_string_lossy()),
            size,
            jstr(d.encoding()),
            jdelim(d.delimiter()),
            d.row_count(),
            d.col_count(),
            d.sheets().len(),
            d.read_only()
        );
    } else {
        println!("文件: {}", d.path().display());
        println!("大小: {}", fmt_size(size));
        println!("编码: {}", d.encoding());
        println!("分隔符: {}", delim_label(d.delimiter()));
        println!("行数: {}", d.row_count());
        println!("列数: {}", d.col_count());
        println!("sheet 数: {}", d.sheets().len());
        println!("只读: {}", if d.read_only() { "是" } else { "否" });
    }
    Ok(())
}

pub fn sheets(args: &[String]) -> Result<(), CliError> {
    let (path, json) = parse_file_opt_json(args, SHEETS_USAGE)?;
    let d = open_doc(&path)?;
    // open_doc 已 wait_ready；core 的 sheets() 在就绪后返回 OnceLock 里的真实名。
    let list = d.sheets();

    if json {
        let mut s = format!(
            "{{\"file\":{},\"count\":{},\"default\":0,\"sheets\":[",
            jstr(&d.path().to_string_lossy()),
            list.len()
        );
        for (i, sh) in list.iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            s.push_str(&format!(
                "{{\"index\":{},\"name\":{},\"default\":{}}}",
                i,
                jstr(&sh.name),
                i == 0
            ));
        }
        s.push_str("]}");
        println!("{s}");
        return Ok(());
    }

    println!("文件: {}", d.path().display());
    println!("共 {} 个 sheet：", list.len());
    if list.is_empty() {
        println!("  （无）");
    }
    for (i, sh) in list.iter().enumerate() {
        let mark = if i == 0 { "*" } else { " " };
        let suffix = if i == 0 { "    （默认打开）" } else { "" };
        println!("  {mark} [{}] {}{suffix}", i + 1, sh.name);
    }
    Ok(())
}

#[derive(Debug, Clone)]
struct InspectOpts {
    rows: usize,
    /// 0 = 全部列
    cols: usize,
    sheet: Option<String>,
    encoding: Option<String>,
    json: bool,
}

impl Default for InspectOpts {
    fn default() -> Self {
        Self {
            rows: 10,
            cols: 0,
            sheet: None,
            encoding: None,
            json: false,
        }
    }
}

/// 取 `--flag value` 或 `--flag=value` 的值，并把 `i` 推进到值上。
fn flag_value(args: &[String], i: &mut usize, flag: &str) -> Result<String, CliError> {
    let cur = &args[*i];
    if let Some((_, v)) = cur.split_once('=') {
        if v.is_empty() {
            return Err(usage_error(format!("{flag} 需要一个值")));
        }
        return Ok(v.to_string());
    }
    *i += 1;
    args.get(*i)
        .cloned()
        .ok_or_else(|| usage_error(format!("{flag} 需要一个值")))
}

fn parse_count(v: &str, flag: &str) -> Result<usize, CliError> {
    v.trim()
        .parse::<usize>()
        .map_err(|_| usage_error(format!("{flag} 需要非负整数，收到：{v}")))
}

fn parse_inspect(args: &[String]) -> Result<(String, InspectOpts), CliError> {
    let mut file: Option<String> = None;
    let mut o = InspectOpts::default();
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--json" {
            o.json = true;
        } else if a == "--rows" || a.starts_with("--rows=") {
            let v = flag_value(args, &mut i, "--rows")?;
            o.rows = parse_count(&v, "--rows")?;
        } else if a == "--cols" || a.starts_with("--cols=") {
            let v = flag_value(args, &mut i, "--cols")?;
            o.cols = parse_count(&v, "--cols")?;
        } else if a == "--sheet" || a.starts_with("--sheet=") {
            o.sheet = Some(flag_value(args, &mut i, "--sheet")?);
        } else if a == "--encoding" || a.starts_with("--encoding=") {
            o.encoding = Some(flag_value(args, &mut i, "--encoding")?);
        } else if a.starts_with("--") {
            return Err(usage_error(format!("未知参数：{a}\n用法：{INSPECT_USAGE}")));
        } else if file.is_none() {
            file = Some(a.to_string());
        } else {
            return Err(usage_error(format!("多余参数：{a}\n用法：{INSPECT_USAGE}")));
        }
        i += 1;
    }
    let file = file.ok_or_else(|| usage_error(format!("缺少文件路径。用法：{INSPECT_USAGE}")))?;
    Ok((file, o))
}

/// 编码名归一化：`UTF-8 BOM` / `utf-8-bom` / `utf_8_bom` 视为同一个。
fn norm_enc(s: &str) -> String {
    s.to_ascii_lowercase().replace(['-', '_', ' '], "")
}

/// `--encoding`：显式指定时走 core 的 `set_encoding_name()`；auto 保持自动识别。
/// 未知编码名是用法错（1）；工作簿的编码由格式决定，不接受手动指定。
fn apply_encoding(d: &mut Doc, requested: &str) -> Result<(), CliError> {
    let req = requested.trim();
    if req.is_empty() || matches!(norm_enc(req).as_str(), "auto" | "detect") {
        return Ok(());
    }
    if Enc::from_name(req).is_none() {
        return Err(usage_error(format!(
            "未知编码：{requested}（可选：auto / utf-8 / utf-8-bom / gbk / gb18030 / utf-16le / utf-16be / latin-1）"
        )));
    }
    if d.is_workbook() {
        return Err(usage_error(format!(
            "Excel 工作簿的编码由文件格式决定，不能指定 --encoding {requested}"
        )));
    }
    d.set_encoding_name(req)?;
    Ok(())
}

/// `--sheet`：按名称定位后调 core 的 `select_sheet(i)`；名字不存在回 1。
fn select_sheet_by_name(d: &mut Doc, requested: &str) -> Result<(), CliError> {
    let names: Vec<String> = d.sheets().iter().map(|s| s.name.clone()).collect();
    let Some(idx) = names.iter().position(|n| n == requested) else {
        return Err(usage_error(format!(
            "找不到 sheet：「{requested}」。现有 sheet：{}",
            if names.is_empty() {
                "（无）".to_string()
            } else {
                names.join("、")
            }
        )));
    };
    d.select_sheet(idx)?;
    Ok(())
}

pub fn inspect(args: &[String]) -> Result<(), CliError> {
    let (path, o) = parse_inspect(args)?;
    let mut d = open_doc(&path)?;
    apply_encoding(&mut d, o.encoding.as_deref().unwrap_or("auto"))?;
    if let Some(name) = &o.sheet {
        select_sheet_by_name(&mut d, name)?;
    }

    let total_rows = d.row_count();
    let total_cols = d.col_count();
    let take = o.rows.min(total_rows);
    let preview: Vec<Vec<String>> = d
        .page(0, take)
        .into_iter()
        .map(|row| {
            if o.cols == 0 {
                row
            } else {
                row.into_iter().take(o.cols).collect()
            }
        })
        .collect();
    let shown_cols = preview.iter().map(|r| r.len()).max().unwrap_or(0);
    let active = d.active_sheet();
    let sheet_name = d
        .sheets()
        .get(active)
        .map(|s| s.name.clone())
        .unwrap_or_default();

    if o.json {
        let mut s = format!(
            "{{\"file\":{},\"encoding\":{},\"delimiter\":{},\"sheet\":{},\"total_rows\":{},\"total_cols\":{},\"preview_rows\":{},\"preview\":[",
            jstr(&d.path().to_string_lossy()),
            jstr(d.encoding()),
            jdelim(d.delimiter()),
            jstr(&sheet_name),
            total_rows,
            total_cols,
            preview.len()
        );
        for (i, row) in preview.iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            s.push_str(&jarr(row));
        }
        s.push_str("]}");
        println!("{s}");
        return Ok(());
    }

    println!("文件: {}", d.path().display());
    println!(
        "编码: {}    分隔符: {}    sheet: {}（共 {} 个）",
        d.encoding(),
        delim_label(d.delimiter()),
        sheet_name,
        d.sheets().len()
    );
    println!("总行数: {}    总列数: {}", total_rows, total_cols);
    println!(
        "预览: 前 {} 行 × {} 列{}",
        preview.len(),
        shown_cols,
        if o.cols == 0 { "（全部列）" } else { "" }
    );
    for (i, row) in preview.iter().enumerate() {
        println!("{:>6} | {}", i + 1, row.join(" | "));
    }
    if preview.is_empty() {
        if total_rows == 0 {
            println!("（文件没有数据行）");
        } else {
            println!("（--rows {}，未输出数据行）", o.rows);
        }
    }
    Ok(())
}

/// xls / ods 只读（REQ-070）：在打印任何「修改 / 追加」摘要之前就拒绝，
/// 避免用户误以为即将写盘。扩展名口径与 `write::kind_of` 保持一致。
///
/// TODO(备份目标，后续项)：这里和 `write::kind_of` 都取原始扩展名，而 core 的
/// `effective_extension` 会去掉 `.bak-时间戳`。因此 `set book.xlsx.bak-…` /
/// `mini.ods.bak-…` 的写目标语义目前不对（实测 4/5）。
/// 修法：core 公开 `effective_extension`，write 的 `kind_of` 与这里共用，
/// 不再保留第三份扩展名逻辑。验收钉两条：
/// ① `set book.xlsx.bak-…` 按 xlsx 正常写（xlsx 本可写，优于报 3）；
/// ② `.bak-*.xlsx/.ods` 至少不得按 Delimited 重写，退出码 3/0 而非 5。
/// 当前不会毁文件：未知编码 / 只读 guard 会先拒绝；备份仍可正常打开。
fn ensure_writable_format(d: &Doc) -> Result<(), CliError> {
    let ext = d
        .path()
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if matches!(ext.as_str(), "xls" | "ods") {
        return Err(CliError::Open(OpenError::Unsupported(
            "该格式暂不支持保存，可以查看或用其他工具转换".to_string(),
        )));
    }
    Ok(())
}

pub fn set(args: &[String]) -> Result<(), CliError> {
    let mut file: Option<String> = None;
    let mut cell: Option<String> = None;
    let mut dry_run = false;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--dry-run" {
            dry_run = true;
        } else if a == "--cell" {
            i += 1;
            let v = args.get(i).ok_or_else(|| {
                usage_error(format!(
                    "--cell 需要一个值，例如 B7=新值\n用法：{SET_USAGE}"
                ))
            })?;
            cell = Some(v.clone());
        } else if let Some(v) = a.strip_prefix("--cell=") {
            cell = Some(v.to_string());
        } else if a.starts_with("--") {
            return Err(usage_error(format!("未知参数：{a}\n用法：{SET_USAGE}")));
        } else if file.is_none() {
            file = Some(a.to_string());
        } else {
            return Err(usage_error(format!("多余参数：{a}\n用法：{SET_USAGE}")));
        }
        i += 1;
    }
    let file = file.ok_or_else(|| usage_error(format!("缺少文件路径。用法：{SET_USAGE}")))?;
    let spec =
        cell.ok_or_else(|| usage_error(format!("缺少 --cell，例如 B7=新值\n用法：{SET_USAGE}")))?;
    let (addr_s, value) = spec.split_once('=').ok_or_else(|| {
        usage_error(format!(
            "--cell 格式应为「地址=值」，例如 B7=新值\n用法：{SET_USAGE}"
        ))
    })?;
    let addr = CellAddr::parse(addr_s)?;

    let mut d = open_doc(&file)?;
    ensure_writable_format(&d)?;
    if addr.row >= d.row_count() {
        return Err(CliError::Validation(format!(
            "单元格地址越界：{} 的行号 {} 超出范围（文件共 {} 行）",
            addr.display(),
            addr.row + 1,
            d.row_count()
        )));
    }
    if addr.col >= d.col_count() {
        return Err(CliError::Validation(format!(
            "单元格地址越界：{} 的列 {} 超出范围（文件共 {} 列）",
            addr.display(),
            super::address::col_name(addr.col),
            d.col_count()
        )));
    }
    let old = d.cell_raw(addr.row, addr.col).unwrap_or_default();

    if dry_run {
        println!("[dry-run] 文件: {}", d.path().display());
        println!(
            "  单元格: {} → 第 {} 行第 {} 列（0 基：行 {}，列 {}）",
            addr.display(),
            addr.row + 1,
            addr.col + 1,
            addr.row,
            addr.col
        );
        println!("  原值: {old:?}");
        println!("  新值: {value:?}");
        println!(
            "  编码: {}    分隔符: {}",
            d.encoding(),
            delim_label(d.delimiter())
        );
        println!("  未写入任何字节，文件哈希不变。");
        return Ok(());
    }

    let mut session = EditSession::new(&d);
    session.set_cell(addr.row, addr.col, value.to_string())?;
    let report = commit_save(&mut d, &mut session)?;
    println!("修改: {} = {value:?}（原值 {old:?}）", addr.display());
    print_save_report(&report);

    // 契约 1.1：remap 后必须真的读到新文件。CSV 可在同一进程回读验证；
    // xlsx 的 remap 不重新解析（core 契约），由重新打开的进程确认。
    if !d.is_workbook() {
        let now = d.cell_raw(addr.row, addr.col).unwrap_or_default();
        println!("回读校验: {} = {now:?}", addr.display());
        if now != value {
            return Err(CliError::Internal(format!(
                "写回后回读不一致：{} 期望 {value:?}，实际 {now:?}",
                addr.display()
            )));
        }
    }
    Ok(())
}

/// 落盘公共路径：`unmap`（Windows 上 rename 不能覆盖仍被映射的文件）→
/// `save(None)` → `remap`。`SaveReport.warnings` 必须打到 stderr——那是
/// 「日期没法识别、已按文本保存」这类静默降级的唯一出口。
fn commit_save(d: &mut Doc, session: &mut EditSession) -> Result<SaveReport, CliError> {
    d.unmap();
    let result = session.save(None);
    d.remap();
    result.map_err(CliError::from)
}

/// 保存成功后才打印摘要，避免「修改 / 追加」先出现、随后才报写盘失败。
/// `warnings` 必须走 stderr（日期无法识别等降级提示的唯一出口）。
fn print_save_report(report: &SaveReport) {
    println!("已保存: {}", report.target.display());
    if let Some(backup) = &report.backup {
        println!("备份: {}", backup.display());
    }
    println!("写入后总行数: {}", report.rows_written);
    for warning in &report.warnings {
        eprintln!("警告：{warning}");
    }
}

pub fn append(args: &[String]) -> Result<(), CliError> {
    let mut file: Option<String> = None;
    let mut row: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--row" {
            i += 1;
            let v = args.get(i).ok_or_else(|| {
                usage_error(format!(
                    "--row 需要一个值，例如 \"a,b,c\"\n用法：{APPEND_USAGE}"
                ))
            })?;
            row = Some(v.clone());
        } else if let Some(v) = a.strip_prefix("--row=") {
            row = Some(v.to_string());
        } else if a.starts_with("--") {
            return Err(usage_error(format!("未知参数：{a}\n用法：{APPEND_USAGE}")));
        } else if file.is_none() {
            file = Some(a.to_string());
        } else {
            return Err(usage_error(format!("多余参数：{a}\n用法：{APPEND_USAGE}")));
        }
        i += 1;
    }
    let file = file.ok_or_else(|| usage_error(format!("缺少文件路径。用法：{APPEND_USAGE}")))?;
    let row_text = row
        .ok_or_else(|| usage_error(format!("缺少 --row，例如 \"a,b,c\"\n用法：{APPEND_USAGE}")))?;

    let mut d = open_doc(&file)?;
    ensure_writable_format(&d)?;
    let rows_before = d.row_count();
    // xlsx 没有分隔符概念，追加行按逗号解析；xls/ods 会在 append_row 里
    // 以 NotSupported 拒绝（exit 3），不会走到落盘。
    let delim = d.delimiter().unwrap_or(',');
    let fields = split_row(&row_text, delim);

    let mut session = EditSession::new(&d);
    session.append_row(fields.clone())?;
    let report = commit_save(&mut d, &mut session)?;

    println!("文件: {}", d.path().display());
    println!(
        "编码: {}    分隔符: {}",
        d.encoding(),
        delim_label(d.delimiter())
    );
    println!(
        "追加前: {rows_before} 行，追加后: {} 行",
        report.rows_written
    );
    println!(
        "追加位置: 最后一个有内容的行之后（REQ-066）；按当前分隔符解析出 {} 个字段：",
        fields.len()
    );
    for (i, f) in fields.iter().enumerate() {
        println!("  {:>2} | {f:?}", i + 1);
    }
    print_save_report(&report);

    if !d.is_workbook() {
        let total = d.row_count();
        println!(
            "回读校验: 末行 {:?}",
            d.page(total.saturating_sub(1), 1).first()
        );
    }
    Ok(())
}

struct SelftestItem {
    name: &'static str,
    ok: bool,
    detail: String,
}

fn pass(name: &'static str, detail: impl Into<String>) -> SelftestItem {
    SelftestItem {
        name,
        ok: true,
        detail: detail.into(),
    }
}

fn fail(name: &'static str, detail: impl Into<String>) -> SelftestItem {
    SelftestItem {
        name,
        ok: false,
        detail: detail.into(),
    }
}

fn nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

fn check_encoding(dir: &Path) -> SelftestItem {
    let name = "编码识别";
    // GBK
    let gbk_path = dir.join("gbk.csv");
    let (gbk_bytes, _, _) = encoding_rs::GBK.encode("姓名,城市\n张三,北京\n");
    if let Err(e) = fs::write(&gbk_path, &gbk_bytes) {
        return fail(name, format!("写临时文件失败：{e}"));
    }
    match Doc::open(&gbk_path) {
        Ok(d) => {
            if d.encoding() != "GBK" {
                return fail(name, format!("GBK 文件被识别成：{}", d.encoding()));
            }
            let cell = d
                .page(1, 1)
                .first()
                .and_then(|r| r.get(1))
                .cloned()
                .unwrap_or_default();
            if cell != "北京" {
                return fail(name, format!("GBK 解码结果不对：{cell:?}"));
            }
        }
        Err(e) => return fail(name, format!("打开 GBK 临时文件失败：{e}")),
    }

    // UTF-8 BOM
    let bom_path = dir.join("bom.csv");
    let mut bom = vec![0xEF, 0xBB, 0xBF];
    bom.extend_from_slice(b"a,b\n1,2\n");
    if let Err(e) = fs::write(&bom_path, &bom) {
        return fail(name, format!("写 BOM 临时文件失败：{e}"));
    }
    match Doc::open(&bom_path) {
        Ok(d) => {
            if d.encoding() != "UTF-8 BOM" {
                return fail(name, format!("BOM 文件被识别成：{}", d.encoding()));
            }
            let cell = d
                .page(0, 1)
                .first()
                .and_then(|r| r.first())
                .cloned()
                .unwrap_or_default();
            if cell != "a" {
                return fail(name, format!("BOM 未剥离，首格为：{cell:?}"));
            }
        }
        Err(e) => return fail(name, format!("打开 BOM 临时文件失败：{e}")),
    }

    // 纯 UTF-8
    let utf8_path = dir.join("utf8.csv");
    if let Err(e) = fs::write(&utf8_path, "x,y\n3,4\n") {
        return fail(name, format!("写 UTF-8 临时文件失败：{e}"));
    }
    match Doc::open(&utf8_path) {
        Ok(d) => {
            if d.encoding() != "UTF-8" {
                return fail(name, format!("UTF-8 文件被识别成：{}", d.encoding()));
            }
        }
        Err(e) => return fail(name, format!("打开 UTF-8 临时文件失败：{e}")),
    }

    pass(name, "GBK / UTF-8 BOM / UTF-8 识别与解码均正确")
}

fn check_parse(dir: &Path) -> SelftestItem {
    let name = "解析与分隔符";
    let quoted = dir.join("quoted.csv");
    if let Err(e) = fs::write(&quoted, "name,note\n\"张,三\",\"他说\"\"好\"\"\"\n") {
        return fail(name, format!("写临时文件失败：{e}"));
    }
    match Doc::open(&quoted) {
        Ok(d) => {
            if d.delimiter() != Some(',') {
                return fail(name, format!("逗号分隔被识别成：{:?}", d.delimiter()));
            }
            let row = d.page(1, 1);
            let got = row.first().cloned().unwrap_or_default();
            let want = vec!["张,三".to_string(), "他说\"好\"".to_string()];
            if got != want {
                return fail(name, format!("引号解析结果不对：{got:?}，应为 {want:?}"));
            }
        }
        Err(e) => return fail(name, format!("打开引号临时文件失败：{e}")),
    }

    let semi = dir.join("semi.csv");
    if let Err(e) = fs::write(&semi, "a;b;c\n1;2;3\n") {
        return fail(name, format!("写分号临时文件失败：{e}"));
    }
    match Doc::open(&semi) {
        Ok(d) => {
            if d.delimiter() != Some(';') {
                return fail(name, format!("分号分隔被识别成：{:?}", d.delimiter()));
            }
            if d.col_count() != 3 {
                return fail(name, format!("分号文件列数为 {}，应为 3", d.col_count()));
            }
            let got = d.page(1, 1).first().cloned().unwrap_or_default();
            if got != vec!["1", "2", "3"] {
                return fail(name, format!("分号切分结果不对：{got:?}"));
            }
        }
        Err(e) => return fail(name, format!("打开分号临时文件失败：{e}")),
    }

    pass(name, "引号内逗号、\"\" 转义、分号分隔识别均正确")
}

fn check_backup(dir: &Path) -> SelftestItem {
    let name = "备份";
    let path = dir.join("backup.csv");
    let original: &[u8] = b"a,b\n1,2\n";
    if let Err(e) = fs::write(&path, original) {
        return fail(name, format!("写临时文件失败：{e}"));
    }
    let mut d = match Doc::open(&path) {
        Ok(d) => d,
        Err(e) => return fail(name, format!("打开临时文件失败：{e}")),
    };
    if let Err(e) = d.wait_ready() {
        return fail(name, format!("等待就绪失败：{e}"));
    }
    let mut session = EditSession::new(&d);
    if let Err(e) = session.set_cell(0, 0, "9".to_string()) {
        return fail(name, format!("改单元格失败：{e}"));
    }
    d.unmap();
    let result = session.save(None);
    d.remap();
    let report = match result {
        Ok(r) => r,
        Err(e) => return fail(name, format!("保存失败：{e}")),
    };
    let Some(backup) = report.backup else {
        return fail(name, "保存后没有生成 .bak 备份");
    };
    let file_name = backup
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    if !file_name.starts_with("backup.csv.bak-") {
        return fail(name, format!("备份文件名不合规：{file_name}"));
    }
    let backup_bytes = match fs::read(&backup) {
        Ok(b) => b,
        Err(e) => return fail(name, format!("读取备份失败：{e}")),
    };
    if backup_bytes != original {
        return fail(name, "备份内容与保存前原文件不一致");
    }
    let after = match fs::read(&path) {
        Ok(b) => b,
        Err(e) => return fail(name, format!("读取原文件失败：{e}")),
    };
    if after == original {
        return fail(name, "保存后原文件内容未变化");
    }
    pass(name, "保存前生成 .bak-时间戳，内容与保存前原文件逐字节一致")
}

fn check_writeback(dir: &Path) -> SelftestItem {
    let name = "写回往返";

    // 1) UTF-8：改一格 + 末尾追加一行，重新打开回读。
    let path = dir.join("rw.csv");
    if let Err(e) = fs::write(&path, "a,b\n1,2\n") {
        return fail(name, format!("写临时文件失败：{e}"));
    }
    let mut d = match Doc::open(&path) {
        Ok(d) => d,
        Err(e) => return fail(name, format!("打开临时文件失败：{e}")),
    };
    if let Err(e) = d.wait_ready() {
        return fail(name, format!("等待就绪失败：{e}"));
    }
    let mut session = EditSession::new(&d);
    if let Err(e) = session.set_cell(0, 0, "9".to_string()) {
        return fail(name, format!("改单元格失败：{e}"));
    }
    if let Err(e) = session.append_row(vec!["3".to_string(), "4".to_string()]) {
        return fail(name, format!("追加行失败：{e}"));
    }
    d.unmap();
    let result = session.save(None);
    d.remap();
    if let Err(e) = result {
        return fail(name, format!("保存失败：{e}"));
    }
    drop(d);

    let reopened = match Doc::open(&path) {
        Ok(d) => d,
        Err(e) => return fail(name, format!("重新打开失败：{e}")),
    };
    if let Err(e) = reopened.wait_ready() {
        return fail(name, format!("重新等待就绪失败：{e}"));
    }
    if reopened.cell_raw(0, 0).as_deref() != Some("9") {
        return fail(
            name,
            format!("改单元格回读不对：{:?}", reopened.cell_raw(0, 0)),
        );
    }
    if reopened.row_count() != 3 {
        return fail(
            name,
            format!("追加后行数为 {}，应为 3", reopened.row_count()),
        );
    }
    let last = reopened.page(2, 1);
    if last.first().map(Vec::as_slice) != Some(["3".to_string(), "4".to_string()].as_slice()) {
        return fail(name, format!("追加行回读不对：{last:?}"));
    }
    drop(reopened);

    // 2) GBK：新值必须含中文，验证写回没有被统一转成 UTF-8（REQ-034）。
    let gbk = dir.join("gbk.csv");
    let (gbk_bytes, _, _) = encoding_rs::GBK.encode("编号,城市\n1,北京\n");
    if let Err(e) = fs::write(&gbk, &gbk_bytes) {
        return fail(name, format!("写 GBK 临时文件失败：{e}"));
    }
    let mut d = match Doc::open(&gbk) {
        Ok(d) => d,
        Err(e) => return fail(name, format!("打开 GBK 临时文件失败：{e}")),
    };
    if let Err(e) = d.wait_ready() {
        return fail(name, format!("等待 GBK 就绪失败：{e}"));
    }
    let mut session = EditSession::new(&d);
    if let Err(e) = session.set_cell(1, 1, "测试".to_string()) {
        return fail(name, format!("改 GBK 单元格失败：{e}"));
    }
    d.unmap();
    let result = session.save(None);
    d.remap();
    if let Err(e) = result {
        return fail(name, format!("保存 GBK 文件失败：{e}"));
    }
    drop(d);

    let raw = match fs::read(&gbk) {
        Ok(b) => b,
        Err(e) => return fail(name, format!("读取 GBK 写回结果失败：{e}")),
    };
    if raw.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return fail(name, "GBK 文件写回后出现 UTF-8 BOM");
    }
    if std::str::from_utf8(&raw).is_ok() {
        return fail(name, "GBK 文件写回后变成了合法 UTF-8");
    }
    let (text, _, _) = encoding_rs::GBK.decode(&raw);
    if !text.contains("测试") {
        return fail(name, "GBK 写回后找不到新写入的中文「测试」");
    }
    let reopened = match Doc::open(&gbk) {
        Ok(d) => d,
        Err(e) => return fail(name, format!("重新打开 GBK 文件失败：{e}")),
    };
    if let Err(e) = reopened.wait_ready() {
        return fail(name, format!("重新等待 GBK 就绪失败：{e}"));
    }
    if reopened.cell_raw(1, 1).as_deref() != Some("测试") {
        return fail(
            name,
            format!("GBK 单元格回读不对：{:?}", reopened.cell_raw(1, 1)),
        );
    }

    pass(
        name,
        "改一格 + 追加行落盘可回读；GBK 中文写回无 BOM、非 UTF-8、回读一致",
    )
}

pub fn selftest(args: &[String]) -> Result<(), CliError> {
    if !args.is_empty() {
        return Err(usage_error(
            "selftest 不需要参数。用法：csv-reader selftest",
        ));
    }

    println!("csv-reader 自检");
    let dir = std::env::temp_dir().join(format!(
        "csv-reader-selftest-{}-{}",
        std::process::id(),
        nanos()
    ));
    if let Err(e) = fs::create_dir_all(&dir) {
        eprintln!("错误：无法创建自检临时目录 {}：{e}", dir.display());
        return Err(CliError::Internal("自检无法创建临时目录".to_string()));
    }

    let items = vec![
        check_encoding(&dir),
        check_parse(&dir),
        check_backup(&dir),
        check_writeback(&dir),
    ];
    let _ = fs::remove_dir_all(&dir);

    let failed = items.iter().filter(|it| !it.ok).count();
    for it in &items {
        println!(
            "[{}] {}：{}",
            if it.ok { "通过" } else { "失败" },
            it.name,
            it.detail
        );
    }
    println!(
        "结果：{} 项通过，{} 项失败（共 {} 项）",
        items.len() - failed,
        failed,
        items.len()
    );
    if failed > 0 {
        Err(CliError::Internal(format!("自检有 {failed} 项失败")))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn inspect_defaults() {
        let (file, o) = parse_inspect(&args(&["a.csv"])).unwrap();
        assert_eq!(file, "a.csv");
        assert_eq!((o.rows, o.cols), (10, 0));
        assert!(!o.json);
        assert!(o.sheet.is_none() && o.encoding.is_none());
    }

    #[test]
    fn inspect_accepts_space_and_equals_forms() {
        let (_, o) = parse_inspect(&args(&[
            "a.csv",
            "--rows",
            "2",
            "--cols=3",
            "--sheet=Sheet2",
            "--encoding",
            "gbk",
            "--json",
        ]))
        .unwrap();
        assert_eq!((o.rows, o.cols), (2, 3));
        assert_eq!(o.sheet.as_deref(), Some("Sheet2"));
        assert_eq!(o.encoding.as_deref(), Some("gbk"));
        assert!(o.json);
    }

    #[test]
    fn inspect_rejects_bad_input() {
        assert!(parse_inspect(&args(&[])).is_err());
        assert!(parse_inspect(&args(&["a.csv", "b.csv"])).is_err());
        assert!(parse_inspect(&args(&["a.csv", "--bogus"])).is_err());
        assert!(parse_inspect(&args(&["a.csv", "--rows"])).is_err());
        assert!(parse_inspect(&args(&["a.csv", "--rows", "x"])).is_err());
        assert!(parse_inspect(&args(&["a.csv", "--rows", "-1"])).is_err());
    }

    #[test]
    fn encoding_aliases_normalize() {
        // 只测名字归一化这一层；真正切换编码等 core（F2）。
        for (req, det, ok) in [
            ("auto", "UTF-8", true),
            ("utf-8", "UTF-8", true),
            ("UTF8", "UTF-8", true),
            ("utf-8-bom", "UTF-8 BOM", true),
            ("gb18030", "GBK", true),
            ("gbk", "UTF-8", false),
            ("latin1", "GBK", false),
        ] {
            let norm = norm_enc(req);
            let detnorm = norm_enc(det);
            let matched = match norm.as_str() {
                "auto" | "detect" => true,
                "utf8" => detnorm == "utf8",
                "utf8bom" => detnorm == "utf8bom",
                "gbk" | "gb2312" | "gb18030" => detnorm == "gbk",
                _ => false,
            };
            assert_eq!(matched, ok, "请求 {req} / 识别 {det}");
        }
    }
}
