//! cli：七个命令。归属 `dev-cli`。
//!
//! 铁律：只通过 `core::Doc` 取数，CLI 不自己读文件、不自己解析表格。
//! 退出码按 REQ-091：0 成功 / 1 用法 / 2 不可读 / 3 格式或损坏 /
//! 4 数据校验 / 5 写盘 / 6 内部。
//!
//! ## 接线状态（core F1/F2 与 write F5/F6 已全部接完）
//!
//! - `open_doc()` 统一 `Doc::open` 后 `wait_ready()?`；坏 xlsx 原样上抛 →
//!   `CliError::Open` → exit 3，绝不打印「0 行」的假成功。
//! - `sheets()` 直接用 core OnceLock 的真实名（无需 `sync_sheets()`）；
//!   `inspect --sheet` 走 `select_sheet(i)`；`--encoding` 走 `set_encoding_name()`。
//! - `set` / `append`：`EditSession::new` 取快照 → `unmap` → `save(None)` →
//!   `remap`；`WriteError` 映射 BadAddress→4 / NotSupported→3 /
//!   Permission|WriteFailed→5 / Internal→6；`SaveReport.warnings` 一律打到 stderr。
//! - `selftest`：编码识别、解析、备份、写回往返（含 GBK 中文）全部真跑。

mod address;
mod bench;
mod cmds;
mod json;

use std::fmt;
use std::path::Path;

use crate::core::{CoreError, Doc, OpenError};
use crate::write::WriteError;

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
                           / utf-16le / utf-16be / latin-1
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
说明：set/append 落盘前自动生成 .bak-时间戳备份；降级警告（如日期无法识别）
      输出到 stderr。所有命令不弹窗、不需要显示器。
";

/// CLI 自己的错误分类；退出码映射见 `code()`。
#[derive(Debug)]
pub enum CliError {
    /// 参数缺失、未知参数、地址格式写错 → 1
    Usage(String),
    /// core 打开文件失败 → 2 / 3 / 6
    Open(OpenError),
    /// 数据校验失败（单元格地址越界等） → 4；sheet 名不存在属参数错 → 1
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

impl From<CoreError> for CliError {
    fn from(e: CoreError) -> Self {
        match e {
            CoreError::BadAddress(m) => CliError::Validation(m),
            CoreError::Unsupported(m) => CliError::Open(OpenError::Unsupported(m)),
            CoreError::Internal(m) => CliError::Internal(m),
        }
    }
}

impl From<WriteError> for CliError {
    fn from(e: WriteError) -> Self {
        match e {
            WriteError::BadAddress(m) => CliError::Validation(m),
            WriteError::NotSupported(m) => CliError::Open(OpenError::Unsupported(m)),
            WriteError::Permission(m) | WriteError::WriteFailed(m) => CliError::Write(m),
            WriteError::Internal(m) => CliError::Internal(m),
        }
    }
}

pub fn usage_error(msg: impl Into<String>) -> CliError {
    CliError::Usage(msg.into())
}

/// 唯一的打开入口。UI 与 CLI 同走 core。
///
/// `wait_ready()` 对所有命令统一生效：CSV 立即 Ok；xlsx/xls/ods 阻塞到后台
/// 解析完成（core 内有 120s 超时，失败/超时返回 Err）。这样 `info` / `sheets` /
/// `inspect` 不可能在未就绪时读到 0 行并假成功。
pub fn open_doc(path: &str) -> Result<Doc, CliError> {
    let d = Doc::open(Path::new(path))?;
    d.wait_ready()?;
    Ok(d)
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

/// Rust 默认忽略 SIGPIPE；stdout 被 `| head` 之类提前关闭时 `println!` 会 panic。
/// 恢复系统默认行为（按 SIGPIPE 退出），与常规 Unix CLI 一致。Windows 无此信号。
#[cfg(unix)]
fn restore_sigpipe() {
    extern "C" {
        fn signal(signum: i32, handler: Option<extern "C" fn(i32)>) -> Option<extern "C" fn(i32)>;
    }
    const SIGPIPE: i32 = 13;
    // SIG_DFL 是空函数指针，用 None 表示。
    unsafe {
        signal(SIGPIPE, None);
    }
}

#[cfg(not(unix))]
fn restore_sigpipe() {}

pub fn run(args: &[String]) -> i32 {
    restore_sigpipe();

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::write::WriteError;

    #[test]
    fn open_error_exit_codes() {
        assert_eq!(CliError::from(OpenError::NotFound("x".into())).code(), 2);
        assert_eq!(
            CliError::from(OpenError::PermissionDenied("x".into())).code(),
            2
        );
        assert_eq!(CliError::from(OpenError::Unsupported("x".into())).code(), 3);
        assert_eq!(CliError::from(OpenError::Corrupt("x".into())).code(), 3);
        assert_eq!(CliError::from(OpenError::Internal("x".into())).code(), 6);
    }

    #[test]
    fn core_error_exit_codes() {
        assert_eq!(CliError::from(CoreError::BadAddress("x".into())).code(), 4);
        assert_eq!(CliError::from(CoreError::Unsupported("x".into())).code(), 3);
        assert_eq!(CliError::from(CoreError::Internal("x".into())).code(), 6);
    }

    #[test]
    fn write_error_exit_codes() {
        // AC-59a 的关键映射：写盘失败必须是 5，格式不支持 3。
        assert_eq!(CliError::from(WriteError::BadAddress("x".into())).code(), 4);
        assert_eq!(
            CliError::from(WriteError::NotSupported("x".into())).code(),
            3
        );
        assert_eq!(CliError::from(WriteError::Permission("x".into())).code(), 5);
        assert_eq!(
            CliError::from(WriteError::WriteFailed("x".into())).code(),
            5
        );
        assert_eq!(CliError::from(WriteError::Internal("x".into())).code(), 6);
    }
}
