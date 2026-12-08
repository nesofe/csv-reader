#!/usr/bin/env bash
# Windows release 交叉编译，产物复制到 dist/csv-reader.exe。
# 可复现：bash scripts/build-win.sh  （在任意 worktree 里跑都行，脚本自己找根目录）
set -euo pipefail

. "$(dirname "${BASH_SOURCE[0]}")/_env.sh"
cd "$REPO_ROOT"

# 链接靠宿主机的 mingw-w64 gcc。Rust 自带的 self-contained 只有 crt2.o/dllcrt2.o，
# 缺 kernel32/msvcrt/mingwex 等 import lib，单靠 rust-lld 链不起来（实测见 .cargo/config.toml）。
if ! command -v x86_64-w64-mingw32-gcc >/dev/null 2>&1; then
  die "找不到交叉链接器 x86_64-w64-mingw32-gcc。
    交叉编译需要 mingw-w64：Rust 自带的 self-contained CRT 缺 import lib，rust-lld 单独用不了。
    Debian/Ubuntu 装法：sudo apt install mingw-w64"
fi

TARGET=x86_64-pc-windows-gnu
CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"
EXE="$CARGO_TARGET_DIR/$TARGET/release/csv-reader.exe"
DIST="$REPO_ROOT/dist"

# 与 package.sh 同一条防线：dist 若是符号链接，mkdir/cp 会写穿到外部目录。
[[ ! -L "$DIST" ]] || die "dist 是符号链接，拒绝构建：$DIST"

info "cargo build --release --target $TARGET"
cargo build --release --target "$TARGET"

[[ -f "$EXE" ]] || die "编译成功但没找到 $EXE"
mkdir -p "$DIST"
# 先删目标再复制：若 dist/csv-reader.exe 被换成符号链接，cp 会顺着链接写穿到外部文件。
rm -f "$DIST/csv-reader.exe"
cp "$EXE" "$DIST/csv-reader.exe"

SIZE="$(stat -c%s "$DIST/csv-reader.exe")"
info "输出：$DIST/csv-reader.exe"
printf '大小：%s 字节（%s）\n' "$SIZE" "$(du -h "$DIST/csv-reader.exe" | cut -f1)"
file "$DIST/csv-reader.exe"

# 单文件绿色运行的硬要求：PE32+ GUI 子系统（不是 console，否则双击会弹黑框）
if ! file "$DIST/csv-reader.exe" | grep -q 'PE32+ executable (GUI)'; then
  die "产物不是 PE32+ (GUI)，检查 src/main.rs 的 windows_subsystem 属性"
fi
