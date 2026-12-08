# csv-reader

Windows 单文件绿色 exe：打开 **CSV / TSV / TXT / XLSX / XLS / ODS** → 看清 → 找到 → 少量修正 → 存回。
同一套能力可用 CLI 调用，无显示器也能跑。

## 状态

**V1 开发中。** P1 探针已通过（交叉编译出的 exe 在真 Windows 上能开、能滚 10 万行），当前在各 feature 分支上开发。

| 模块 | 状态 |
| --- | --- |
| 交叉编译 → Windows exe | ✅ 已验证（6.6 MB，`PE32+ (GUI) x86-64`，人类真机双击通过） |
| 数据层：6 格式 / 编码 / 引号内换行 | ✅ 已合并（含 GBK 稀疏中文回归修复） |
| 表格显示与导航 | ✅ 已合并（自绘虚拟滚动、列宽、冻结首列、Ctrl+G） |
| CLI 七命令 | ✅ 已合并（含 `set`/`append`/`selftest` 写回） |
| 编辑与原子写回 | ✅ 数据层已合并（原子替换、备份、xlsx 类型保真） |
| 搜索 / 筛选 / 排序 | 🔄 逻辑完成，审查中 |
| 编辑态与键位 | 🔄 状态机完成，审查中 |
| UI 接线（搜索/编辑/保存入口） | 🔄 进行中 |
| 打包与构建脚本 | ✅ 已合并 |

验收状态见 [docs/AC-LEDGER.md](docs/AC-LEDGER.md)，决策与理由见 [docs/DECISIONS.md](docs/DECISIONS.md)，需求单见 [REQ.md](REQ.md)。

## 构建

需要 Rust 工具链 **和 mingw-w64**（交叉编译的链接器）：

```bash
sudo apt install -y mingw-w64 zip
rustup target add x86_64-pc-windows-gnu
bash scripts/build-win.sh          # 产出 dist/csv-reader.exe
bash scripts/package.sh            # 产出 dist/csv-reader-<版本>-win64.zip
```

`build-win.sh` 会先检查 mingw-w64 是否存在，缺失时给中文提示并非零退出。

> **打包脚本钉死了样本**：`package.sh` 的样本路径写死为开发机上的 10 万行生成样本，
> 并校验行数、特征字段与 sha256。改动样本必须同时改脚本并重新审查——
> 这是为了防止真实业务数据被误打进公开的发行包。

> 注意：仅靠 Rust 自带的 self-contained CRT **不够**——它只有 `crt2.o` / `dllcrt2.o`，
> 缺少 `msvcrt` / `mingw32` / `kernel32` 等 import lib，必须装 mingw-w64。

## 已经钉死的边界

- **只读为主**：编辑仅限「改单元格值」与「末尾追加行」，不做插入/删除中间行、不做多选区矩阵复制。
- **备份不是撤销层**：`.bak-时间戳` 是文件级灾难恢复；`Ctrl+Z` 只回退编辑操作，永不触备份。
- **写回分档**：`csv/tsv/txt` 按原编码写回；`xlsx` 可写但样式/公式/图表会丢失且必须确认；`xls`/`ods` 只读。
- **「和 Excel 一致」的范围**：仅指编辑与导航键位 + 选中行为，不含填充柄、公式栏、Excel 式右键菜单。
- **只读阈值**：超过 20 万行或 50 MB 以只读打开。

## 已知限制（V1 不做，已记账）

- 无 BOM 的纯中文 UTF-16 短文件可能被识别成 GBK（可手动切换）。
- 取消 xlsx 解析会等到当前解析阶段结束才生效。
- xlsx 整表常驻内存，200k 行约 81 MiB；百万行有 GB 级风险。
- 被 Excel 占用时的保存行为只能在真实 Windows 上验证。

## 许可

未选择许可证。按默认版权保留全部权利：可查看，不可使用、修改或再分发。
