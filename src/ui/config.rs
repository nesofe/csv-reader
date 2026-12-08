//! 用户偏好的持久化。
//!
//! REQ-010：配置只放在 exe 同级目录，随 exe 一起拷走。
//! REQ-023：「首行作表头」开关状态在下次打开同类文件时保持。
//!
//! 文件格式是最小 JSON（不引入 serde，Cargo.toml 不归本模块管）：
//!
//! ```json
//! {
//!   "header.csv": false,
//!   "header.tsv": true,
//!   "freeze_first_col": true
//! }
//! ```
//!
//! 解析器刻意写得宽容：只认 `"键" : true|false` 这种片段，其余字符忽略。
//! 这样文件被手工改坏、或将来多出未知键，都不会让程序打不开。

use std::collections::BTreeMap;
use std::path::PathBuf;

use std::fs;

/// 配置文件名，与 exe 同级。
pub const CONFIG_FILE: &str = "csv-reader.json";

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Prefs {
    /// 扩展名（小写，不含点）→ 是否把首行当表头。缺省视为 `true`。
    header_by_ext: BTreeMap<String, bool>,
    /// 首列是否冻结。REQ-042 未要求持久化，但存下来没有副作用。
    pub freeze_first_col: bool,
}

impl Prefs {
    /// 该扩展名的文件是否默认把首行当表头（缺省 `true`，REQ-023）。
    pub fn header_for(&self, ext: &str) -> bool {
        self.header_by_ext.get(ext).copied().unwrap_or(true)
    }

    pub fn set_header(&mut self, ext: &str, on: bool) {
        if ext.is_empty() {
            return;
        }
        self.header_by_ext.insert(ext.to_ascii_lowercase(), on);
    }

    pub fn to_json(&self) -> String {
        let mut parts: Vec<String> = self
            .header_by_ext
            .iter()
            .map(|(ext, on)| format!("  \"header.{ext}\": {on}"))
            .collect();
        parts.push(format!(
            "  \"freeze_first_col\": {}",
            self.freeze_first_col
        ));
        format!("{{\n{}\n}}\n", parts.join(",\n"))
    }

    /// 宽容解析：认不出的片段直接跳过，不会 panic、不会清空已有值。
    pub fn parse_json(text: &str) -> Self {
        let mut prefs = Self::default();
        let mut rest = text;
        while let Some(open) = rest.find('"') {
            let after_open = &rest[open + 1..];
            let Some(close) = after_open.find('"') else {
                break;
            };
            let key = &after_open[..close];
            let after_key = &after_open[close + 1..];
            let Some(value) = parse_value(after_key) else {
                // 键后面不是 `: true|false`，跳过这个键继续。
                rest = after_key;
                continue;
            };
            match key {
                "freeze_first_col" => prefs.freeze_first_col = value.0,
                k if k.starts_with("header.") => {
                    let ext = &k["header.".len()..];
                    if !ext.is_empty() {
                        prefs
                            .header_by_ext
                            .insert(ext.to_ascii_lowercase(), value.0);
                    }
                }
                _ => {}
            }
            rest = value.1;
        }
        prefs
    }
}

/// 从 `" : true ..."` 的尾部解析出布尔值，返回 (值, 剩余文本)。
fn parse_value(mut s: &str) -> Option<(bool, &str)> {
    s = s.trim_start();
    s = s.strip_prefix(':')?;
    s = s.trim_start();
    if let Some(rest) = s.strip_prefix("true") {
        Some((true, rest))
    } else {
        s.strip_prefix("false").map(|rest| (false, rest))
    }
}

/// 配置文件的完整路径：exe 同级。
pub fn config_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    Some(exe.parent()?.join(CONFIG_FILE))
}

/// 读配置。文件不存在、不可读、内容坏掉都退回默认值，绝不阻断启动。
pub fn load() -> Prefs {
    let Some(path) = config_path() else {
        return Prefs::default();
    };
    match fs::read_to_string(path) {
        Ok(text) => Prefs::parse_json(&text),
        Err(_) => Prefs::default(),
    }
}

/// 写配置。失败时返回中文文案，由 UI 决定是否显示。
pub fn save(prefs: &Prefs) -> Result<(), String> {
    let path = config_path().ok_or_else(|| "设置保存失败：找不到程序所在目录".to_string())?;
    fs::write(&path, prefs.to_json())
        .map_err(|e| format!("设置保存失败：{e}（{}）", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 默认首行作表头() {
        let p = Prefs::default();
        assert!(p.header_for("csv"));
        assert!(p.header_for("xlsx"));
        assert!(!p.freeze_first_col);
    }

    #[test]
    fn 关掉后按扩展名记住() {
        let mut p = Prefs::default();
        p.set_header("csv", false);
        assert!(!p.header_for("csv"));
        // 「同类文件」按扩展名区分，其它类型不受影响
        assert!(p.header_for("tsv"));
    }

    #[test]
    fn 序列化再解析可还原() {
        let mut p = Prefs::default();
        p.set_header("csv", false);
        p.set_header("xlsx", true);
        p.freeze_first_col = true;
        let q = Prefs::parse_json(&p.to_json());
        assert_eq!(p, q);
        assert!(!q.header_for("csv"));
        assert!(q.header_for("xlsx"));
        assert!(q.freeze_first_col);
    }

    #[test]
    fn 宽容解析坏内容() {
        // 空文本 / 纯垃圾 → 默认值
        assert_eq!(Prefs::parse_json(""), Prefs::default());
        assert_eq!(Prefs::parse_json("这不是 json"), Prefs::default());

        // 键值中间允许空格、允许未知键、允许尾随垃圾
        let p = Prefs::parse_json(
            "{\"header.csv\" : false, \"future.key\": true, \"freeze_first_col\":true, oops",
        );
        assert!(!p.header_for("csv"));
        assert!(p.freeze_first_col);

        // 键后面不是布尔值时不 panic，后续合法键仍能读到
        let p = Prefs::parse_json("{\"header.csv\": 3, \"header.tsv\": false}");
        assert!(p.header_for("csv"));
        assert!(!p.header_for("tsv"));
    }

    #[test]
    fn 空扩展名不写入() {
        let mut p = Prefs::default();
        p.set_header("", false);
        assert!(p.header_for(""));
    }
}
