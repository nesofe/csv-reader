//! 入口分派。归属 lead。
//!
//! 规则：第一个参数是已知子命令就走 CLI，否则当作文件路径打开 GUI。

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use eframe::egui;

mod cli;
mod core;
mod ui;
mod view;
mod edit;
mod write;

const CLI_COMMANDS: &[&str] = &[
    "info", "sheets", "inspect", "set", "append", "selftest", "bench", "help", "--help", "-h",
];

fn main() -> eframe::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();

    // 故障注入测试钩子（REQ-091）：出现在任意位置都交给 CLI 判定，
    // 避免 `--fault-inject=internal info x.csv` 被当成文件路径去开 GUI
    if args.iter().any(|a| a.starts_with("--fault-inject=")) {
        std::process::exit(cli::run(&args));
    }

    if let Some(first) = args.first() {
        if CLI_COMMANDS.contains(&first.as_str()) {
            std::process::exit(cli::run(&args));
        }
    }

    // GUI：有参数当路径，没有就找 exe 同目录的 sample.csv
    let mut app = ui::App::default();
    let target = args.first().cloned().or_else(|| {
        let dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
        let p = dir.join("sample.csv");
        p.exists().then(|| p.to_string_lossy().into_owned())
    });
    if let Some(path) = target {
        app.load(path);
    }

    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1100.0, 720.0])
            .with_title("csv-reader"),
        ..Default::default()
    };

    eframe::run_native(
        "csv-reader",
        opts,
        Box::new(|_cc| Ok(Box::new(MainApp { inner: app }))),
    )
}

struct MainApp {
    inner: ui::App,
}

impl eframe::App for MainApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.inner.ui(ui);
    }
}
