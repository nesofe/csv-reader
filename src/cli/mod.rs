//! cli：七个命令。归属 `dev-cli`。
//!
//! 铁律：只通过 `core::Doc` 取数，CLI 不自己读文件、不自己解析表格。
//! 退出码按 REQ-091：0 成功 / 1 用法 / 2 不可读 / 3 格式或损坏 /
//! 4 数据校验 / 5 写盘 / 6 内部。
//!
//! 当前已知缺口（等队友交付后接入）：
//! - `set` / `append` 的真实写回：core 尚无写回能力（F5/F6），参数解析、
//!   `--dry-run` 报告、边界校验已完成，落盘前返回退出码 6 并保持文件不变。
//! - `inspect --sheet` 切换非默认 sheet、`--encoding` 切换编码：core 尚无
//!   `select_sheet` / 编码切换 API（F2），会给出中文提示并返回 6。
//! - `selftest` 的「备份」「写回往返」两项因此暂报失败。

mod address;
mod bench;
mod cmds;
mod json;

use std::fmt;
use std::path::Path;

use crate::core::{Doc, OpenError};

pub const USAGE: &str = "\
csv-reader · Windows 表格阅读器

用法：
  csv-reader <文件>                          打开图形界面
  csv-reader info <文件> [--json]            文件大小/编码/分隔符/行数/列数/sheet 数
  csv-reader sheets <文件> [--json]          列出所有 sheet，标出默认打开的那个
  csv-reader inspect <文件> [选项]            内容预览
        --rows N          预览行数（默认 10；0 表示不输出数据行）
        --cols N          预览列数（默认全部）
        --sheet 名称       选择 sheet（多 sheet 文件）
        --encoding 编码    指定编码：auto / utf-8 / utf-8-bom / gbk / gb18030
        --json            输出 JSON，非 ASCII 一律 \\uXXXX 转义
  csv-reader set <文件> --cell B7=值 [--dry-run]   修改一个单元格
        --dry-run         只报告将要改什么，不写盘（文件哈希不变）
  csv-reader append <文件> --row \"a,b,c\"    末尾追加一行（按当前分隔符解析）
  csv-reader selftest                        自检：编码识别 / 解析 / 备份 / 写回往返
  csv-reader bench <文件>                    输出四项性能数字
  csv-reader help                            本帮助

示例：
  csv-reader info 销售.csv
  csv-reader sheets 报表.xlsx
  csv-reader inspect 销售.csv --rows 20 --cols 6
  csv-reader inspect 中文.csv --json > out.json
  csv-reader set 销售.csv --cell B7=北京 --dry-run
  csv-reader append 销售.csv --row \"2026-01-08,北京,42\"
  csv-reader selftest
  csv-reader bench 大文件.csv

退出码：
  0 成功 / 1 用法或参数错 / 2 文件不存在或不可读 / 3 格式不支持或损坏
  4 数据校验失败（如单元格地址越界） / 5 写盘失败 / 6 内部异常
说明：所有命令只走标准输出与标准错误，不弹窗、不需要显示器。
";

/// CLI 自己的错误分类；退出码映射见 `code()`。
#[derive(Debug)]
pub enum CliError {
    /// 参数缺失、未知参数、地址格式写错 → 1
    Usage(String),
    /// core 打开文件失败 → 2 / 3 / 6
    Open(OpenError),
    /// 数据校验失败（越界、sheet 不存在） → 4
    Validation(String),
    /// 写盘失败（无权限、被占用、磁盘满、只读拒绝） → 5
    Write(String),
    /// 内部异常或能力暂缺 → 6
    Internal(String),
}

impl CliError {
    pub fn code(&self) -> i32 {
        match self {
            CliError::Usage(_) => 1,
            CliError::Open(e) => match e {
                OpenError::NotFound(_) | OpenError::PermissionDenied(_) => 2,
                OpenError::Unsupported(_) | OpenError::Corrupt(_) => 3,
                OpenError::Internal(_) => 6,
            },
            CliError::Validation(_) => 4,
            CliError::Write(_) => 5,
            CliError::Internal(_) => 6,
        }
    }
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CliError::Usage(m)
            | CliError::Validation(m)
            | CliError::Write(m)
            | CliError::Internal(m) => f.write_str(m),
            CliError::Open(e) => write!(f, "{e}"),
        }
    }
}

impl From<OpenError> for CliError {
    fn from(e: OpenError) -> Self {
        CliError::Open(e)
    }
}

pub fn usage_error(msg: impl Into<String>) -> CliError {
    CliError::Usage(msg.into())
}

/// 唯一的打开入口。UI 与 CLI 同走 core。
pub fn open_doc(path: &str) -> Result<Doc, CliError> {
    Ok(Doc::open(Path::new(path))?)
}

/// 分隔符的人类可读名（终端展示用；JSON 里仍输出原字符）。
pub fn delim_label(d: Option<char>) -> String {
    match d {
        Some('\t') => "Tab".to_string(),
        Some(',') => "逗号（,）".to_string(),
        Some(';') => "分号（;）".to_string(),
        Some('|') => "竖线（|）".to_string(),
        Some(c) => format!("自定义（{c}）"),
        None => "无（单列）".to_string(),
    }
}

/// 文件大小的人类可读格式，例如 `4791564 字节（4.57 MB）`。
pub fn fmt_size(n: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    if n as f64 >= MB {
        format!("{n} 字节（{:.2} MB）", n as f64 / MB)
    } else if n as f64 >= KB {
        format!("{n} 字节（{:.1} KB）", n as f64 / KB)
    } else {
        format!("{n} 字节")
    }
}

fn is_help(s: &str) -> bool {
    matches!(s, "help" | "--help" | "-h")
}

/// REQ-091 退出码 6 的验收后门：只有带 `fault-injection` 特性编译的测试
/// 二进制才认这个参数；release 构建按「未知参数」返回 1。
fn fault_injection(args: &[String]) -> Option<i32> {
    let hit = args.iter().find(|a| a.starts_with("--fault-inject"))?;
    if hit.as_str() != "--fault-inject=internal" {
        eprintln!("用法错误：未知参数：{hit}");
        eprintln!("\n运行 csv-reader --help 查看全部命令与示例。");
        return Some(1);
    }

    #[cfg(feature = "fault-injection")]
    {
        eprintln!("错误：内部异常（故障注入，仅测试二进制）。");
        Some(6)
    }
    #[cfg(not(feature = "fault-injection"))]
    {
        eprintln!("用法错误：未知参数：{hit}");
        eprintln!("\n运行 csv-reader --help 查看全部命令与示例。");
        Some(1)
    }
}

pub fn run(args: &[String]) -> i32 {
    if args.is_empty() {
        // 无参数由 main 打开 GUI；这里只防御直接调用。
        print!("{USAGE}");
        return 1;
    }

    if let Some(code) = fault_injection(args) {
        return code;
    }

    let cmd = args[0].as_str();
    if is_help(cmd) {
        print!("{USAGE}");
        return 0;
    }
    // `csv-reader <命令> --help` 也给出中文说明与示例。
    if args.get(1).is_some_and(|a| is_help(a)) {
        print!("{USAGE}");
        return 0;
    }

    let rest = &args[1..];
    let result = match cmd {
        "info" => cmds::info(rest),
        "sheets" => cmds::sheets(rest),
        "inspect" => cmds::inspect(rest),
        "set" => cmds::set(rest),
        "append" => cmds::append(rest),
        "selftest" => cmds::selftest(rest),
        "bench" => bench::bench(rest),
        other => Err(usage_error(format!("未知命令：{other}"))),
    };

    match result {
        Ok(()) => 0,
        Err(e) => {
            if matches!(e, CliError::Usage(_)) {
                eprintln!("用法错误：{e}");
                eprintln!("\n运行 csv-reader --help 查看全部命令与示例。");
            } else {
                eprintln!("错误：{e}");
            }
            e.code()
        }
    }
}
