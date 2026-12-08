//! 七个命令里除 `bench` 外的六个。
//!
//! 只通过 `core::Doc` 取数；`set` / `append` 的落盘、`inspect` 的编码/sheet
//! 切换等 core 尚未提供的 API，一律给中文提示并映射退出码 6，不自己读文件。

use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use super::address::CellAddr;
use super::json::{jarr, jdelim, jstr};
use super::{delim_label, fmt_size, open_doc, usage_error, CliError};
use crate::core::{split_row, Doc};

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
    // TODO(接线 1): xlsx/xls/ods 打开后先 doc.wait_ready()?（失败原样上抛 → exit 3，
    // 坏 xlsx 不许打印「0 行」的假成功）；就绪前 row_count()/sheet 数无效。
    let size = fs::metadata(d.path())
        .map(|m| m.len())
        .map_err(|e| CliError::Internal(format!("读取文件大小时失败：{e}")))?;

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
    // TODO(接线 1): xlsx/xls/ods 先 doc.wait_ready()?（失败 exit 3）；真实 sheet 名用
    // doc.sheet_names()，就绪前 sheets() 是文件名占位。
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

// TODO(接线 3): core 提供 set_encoding_name() 后真正切换编码，并删掉下面的 6 兜底。
/// `--encoding` 目前只能校验：core（F2）还没有切换编码的 API。
fn ensure_encoding(d: &Doc, requested: &str) -> Result<(), CliError> {
    let req = requested.trim();
    if req.is_empty() {
        return Ok(());
    }
    let norm = norm_enc(req);
    let detected = d.encoding();
    let det = norm_enc(detected);
    let matched = match norm.as_str() {
        "auto" | "detect" => true,
        "utf8" => det == "utf8",
        "utf8bom" => det == "utf8bom",
        "gbk" | "gb2312" | "gb18030" => det == "gbk",
        // 需求里有、但 core 尚未实现识别/切换的编码
        "latin1" | "utf16le" | "utf16be" => false,
        _ => {
            return Err(usage_error(format!(
                "未知编码：{requested}（可选：auto / utf-8 / utf-8-bom / gbk / gb18030）"
            )))
        }
    };
    if matched {
        Ok(())
    } else {
        Err(CliError::Internal(format!(
            "编码切换尚未由 core 提供（F2）：请求 {requested}，当前自动识别为 {detected}。本次未输出内容。"
        )))
    }
}

// TODO(接线 2): core 提供 select_sheet() 后在这里真正切换；找不到 sheet 仍回 1。
/// `--sheet` 目前只能校验：core（F2）还没有 `select_sheet`。
fn ensure_sheet(d: &Doc, requested: &str) -> Result<(), CliError> {
    let list = d.sheets();
    let names: Vec<&str> = list.iter().map(|s| s.name.as_str()).collect();
    match list.iter().position(|s| s.name == requested) {
        Some(0) => Ok(()),
        Some(_) => Err(CliError::Internal(format!(
            "sheet 切换尚未由 core 提供（F2）：请求「{requested}」。现有 sheet：{}",
            names.join("、")
        ))),
        // 名字不存在属参数/取值错误，按 REQ-091 回 1；只有地址越界这类数据校验才回 4。
        None => Err(CliError::Usage(format!(
            "找不到 sheet：「{requested}」。现有 sheet：{}",
            if names.is_empty() {
                "（无）".to_string()
            } else {
                names.join("、")
            }
        ))),
    }
}

pub fn inspect(args: &[String]) -> Result<(), CliError> {
    let (path, o) = parse_inspect(args)?;
    let d = open_doc(&path)?;
    // TODO(接线 1/2/3): xlsx/xls/ods 先 doc.wait_ready()?（失败原样上抛 → exit 3，
    // 不许打印 0 行）；--sheet 调 select_sheet(i)，--encoding 调 set_encoding_name()，
    // 接好后删掉 ensure_sheet/ensure_encoding 的 6 兜底。
    ensure_encoding(&d, o.encoding.as_deref().unwrap_or("auto"))?;
    if let Some(name) = &o.sheet {
        ensure_sheet(&d, name)?;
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
    let sheet_name = d
        .sheets()
        .first()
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

    let d = open_doc(&file)?;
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

    if d.read_only() {
        return Err(CliError::Write(format!(
            "文件以只读方式打开（超过 20 万行或 50 MB），不能修改：{}",
            d.path().display()
        )));
    }
    // TODO(接线 4): 接 write::EditSession 落盘；写失败映射 WriteError → 5，
    // 并删除下面的 6 兜底（AC-59a 要求写盘失败返回 5）。
    Err(CliError::Internal(
        "写回能力尚未由 core 提供（F5/F6），本次未修改文件。可加 --dry-run 查看将要修改的内容。"
            .to_string(),
    ))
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

    let d = open_doc(&file)?;
    let delim = d
        .delimiter()
        .ok_or_else(|| CliError::Internal("无法确定当前分隔符，无法解析 --row".to_string()))?;
    let fields = split_row(&row_text, delim);

    println!("文件: {}", d.path().display());
    println!(
        "编码: {}    分隔符: {}",
        d.encoding(),
        delim_label(d.delimiter())
    );
    println!("当前行数: {}，追加后: {}", d.row_count(), d.row_count() + 1);
    println!(
        "追加位置: 最后一个有内容的行之后（REQ-066）；按当前分隔符解析出 {} 个字段：",
        fields.len()
    );
    for (i, f) in fields.iter().enumerate() {
        println!("  {:>2} | {f:?}", i + 1);
    }

    if d.read_only() {
        return Err(CliError::Write(format!(
            "文件以只读方式打开（超过 20 万行或 50 MB），不能追加：{}",
            d.path().display()
        )));
    }
    // TODO(接线 4): 接 write::EditSession 落盘；写失败映射 WriteError → 5，
    // 并删除下面的 6 兜底（AC-59a 要求写盘失败返回 5）。
    Err(CliError::Internal(
        "写回能力尚未由 core 提供（F5/F6），本次未修改文件。".to_string(),
    ))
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
        // TODO(接线 5): core/write 就绪后，备份与写回往返改为真跑
        // （临时文件→写回→回读校验），删掉下面这两个硬编码 fail。
        fail("备份", "core 尚未提供备份能力（等待 F5/F6）"),
        fail("写回往返", "core 尚未提供写回能力（等待 F5/F6）"),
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
