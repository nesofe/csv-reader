//! ui：egui 界面。归属 `dev-view`，只许通过 `core::Doc` 取数。
//!
//! 当前状态（lead 搭的骨架）：表格 + 行号 + 列头 + 虚拟滚动 + 打开文件。
//! 归属 `dev-view`：列宽拖拽/双击自适应、冻结首列、Ctrl+G 跳转、进度与取消、搜索高亮、
//! 列筛选、排序、编辑态与 Excel 键位、状态栏（V2）。

use eframe::egui;

use crate::core::{Doc, ScanState};
use egui_extras::{Column, TableBuilder};

pub struct App {
    pub doc: Option<Doc>,
    pub error: Option<String>,
    pub open_ms: f64,
}

impl Default for App {
    fn default() -> Self {
        Self {
            doc: None,
            error: None,
            open_ms: 0.0,
        }
    }
}

impl App {
    pub fn load(&mut self, path: String) {
        let t0 = std::time::Instant::now();
        match Doc::open(std::path::Path::new(&path)) {
            Ok(d) => {
                self.open_ms = t0.elapsed().as_secs_f64() * 1000.0;
                self.doc = Some(d);
                self.error = None;
            }
            Err(e) => {
                self.error = Some(e.to_string());
                self.doc = None;
            }
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui) {
        egui::Panel::top("toolbar").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label("csv-reader");
                ui.separator();
                match &self.doc {
                    Some(d) => ui.label(format!(
                        "{} · {} 行 × {} 列 · {} · 打开 {:.0} ms",
                        d.path().display(),
                        d.row_count(),
                        d.col_count(),
                        d.encoding(),
                        self.open_ms
                    )),
                    None => ui.label("没有打开的文件"),
                };
                if let Some(d) = &self.doc {
                    if let ScanState::Scanning { done, total } = d.scan() {
                        ui.label(format!("解析中 {done}/{total}"));
                    }
                }
            });
            if let Some(e) = &self.error {
                ui.colored_label(egui::Color32::from_rgb(220, 80, 80), e);
            }
        });

        egui::CentralPanel::default().show(ui, |ui| {
            let Some(doc) = &self.doc else {
                ui.label("用命令行参数指定文件，或把 csv 放到 exe 同目录并命名为 sample.csv");
                return;
            };

            let ncols = doc.col_count();
            let mut builder = TableBuilder::new(ui)
                .striped(true)
                .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                .column(Column::exact(72.0))
                // TODO(dev-view): 列宽可拖、双击自适应
                .sense(egui::Sense::click());
            for _ in 0..ncols {
                builder = builder.column(Column::initial(120.0).at_least(48.0).clip(true));
            }

            builder
                .header(20.0, |mut header| {
                    header.col(|ui| {
                        ui.strong("#");
                    });
                    for c in 0..ncols {
                        header.col(|ui| {
                            ui.strong(format!("列{}", c + 1));
                        });
                    }
                })
                .body(|body| {
                    body.rows(18.0, doc.row_count(), |mut row| {
                        let i = row.index();
                        row.col(|ui| {
                            ui.label(i.to_string());
                        });
                        let one = doc.page(i, 1);
                        let cells = one.first();
                        for c in 0..ncols {
                            let text = cells.and_then(|r| r.get(c)).map(String::as_str).unwrap_or("");
                            row.col(|ui| {
                                ui.label(text);
                            });
                        }
                    });
                });
        });
    }
}
