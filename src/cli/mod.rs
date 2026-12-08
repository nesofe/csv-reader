//! cli：七个命令。归属 `dev-cli`。
//!
//! 当前状态（lead 搭的骨架）：只实现 `info`，其余返回退出码 1 并提示未实现。
//! 归属 `dev-cli`：sheets / inspect / set / append / selftest / bench，
//! 以及 `--json` 非 ASCII 转义、退出码 0-6 全映射。

use crate::core::Doc;
use std::path::Path;

pub const USAGE: &str = "\
csv-reader · Windows 表格阅读器

用法：
  csv-reader <文件>                 打开图形界面
  csv-reader info <文件>            输出大小/行数/列数/编码/分隔符
  csv-reader sheets <文件>          列出 sheet
  csv-reader inspect <文件>         预览内容 [--rows N] [--cols N] [--sheet 名] [--json]
  csv-reader set <文件> --cell B7=值  改一个单元格 [--dry-run]
  csv-reader append <文件> --row \"a,b,c\"  末尾追加一行
  csv-reader selftest               环境自检
  csv-reader bench <文件>           输出性能数字

退出码：0 成功 / 1 用法 / 2 不可读 / 3 格式或损坏 / 4 校验 / 5 写盘 / 6 内部
";

fn err_code(e: &crate::core::OpenError) -> i32 {
    use crate::core::OpenError::*;
    match e {
        NotFound(_) | PermissionDenied(_) => 2,
        Unsupported(_) | Corrupt(_) => 3,
        Internal(_) => 6,
    }
}

pub fn run(args: &[String]) -> i32 {
    if args.is_empty() {
        return 1;
    }
    let cmd = args[0].as_str();

    if cmd == "--help" || cmd == "-h" || cmd == "help" {
        print!("{USAGE}");
        return 0;
    }

    match cmd {
        "info" => {
            let Some(path) = args.get(1) else {
                eprintln!("用法：csv-reader info <文件>");
                return 1;
            };
            match Doc::open(Path::new(path)) {
                Ok(d) => {
                    println!("文件: {}", d.path().display());
                    println!("行数: {}", d.row_count());
                    println!("列数: {}", d.col_count());
                    println!("编码: {}", d.encoding());
                    println!(
                        "分隔符: {}",
                        d.delimiter().map(|c| c.to_string()).unwrap_or_else(|| "-".into())
                    );
                    println!("只读: {}", d.read_only());
                    0
                }
                Err(e) => {
                    eprintln!("{e}");
                    err_code(&e)
                }
            }
        }
        // TODO(dev-cli): 以下六个命令
        "sheets" | "inspect" | "set" | "append" | "selftest" | "bench" => {
            eprintln!("命令 {cmd} 尚未实现");
            1
        }
        other => {
            eprintln!("未知命令：{other}\n\n{USAGE}");
            1
        }
    }
}
