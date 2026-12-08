#!/usr/bin/env bash
# 打 Windows 绿色包：dist/csv-reader-<版本>-win64.zip
# 内容只有三个文件：csv-reader.exe / README.md / sample.csv（10 万行样本）。
# 绝不包含 .git、target/、samples/real-*、*.bak-*。
# 用法：bash scripts/package.sh
set -euo pipefail

. "$(dirname "${BASH_SOURCE[0]}")/_env.sh"
cd "$REPO_ROOT"

VER="$(sed -n 's/^version *= *"\([^"]*\)".*/\1/p' Cargo.toml | head -1)"
[[ -n "$VER" ]] || die "Cargo.toml 里读不到 version"
SAMPLE="${SAMPLE_SRC:-$WORKSPACE/csv-reader-spike/data/big-100k.csv}"
[[ -f "$SAMPLE" ]] || die "样本文件不存在：$SAMPLE（可用 SAMPLE_SRC=/path/to.csv 指定）"

# 真实样本绝不入包。SAMPLE_SRC 可以被指到任何文件，zip 自检只看条目名，
# 所以在这里按文件名与路径先把 real-* / *.private.* 拦掉。
SAMPLE_BASE="$(basename "$SAMPLE")"
case "$SAMPLE_BASE" in
  real-* | *.private.*) die "拒绝把真实样本打包：$SAMPLE" ;;
esac
case "$SAMPLE" in
  */samples/real-* | */real-*/* | *.private.*) die "拒绝把真实样本打包：$SAMPLE" ;;
esac


info "1/3 构建 dist/csv-reader.exe"
bash "$REPO_ROOT/scripts/build-win.sh"

info "2/3 组装 $VER 包"
PKG="csv-reader-$VER-win64"
ZIP="$REPO_ROOT/dist/$PKG.zip"
STAGE="$REPO_ROOT/dist/.stage/$PKG"
rm -rf "$REPO_ROOT/dist/.stage"
mkdir -p "$STAGE"
cp "$REPO_ROOT/dist/csv-reader.exe" "$STAGE/csv-reader.exe"
cp "$REPO_ROOT/README.md" "$STAGE/README.md"
cp "$SAMPLE" "$STAGE/sample.csv"
printf '样本：%s（%s 行）\n' "$SAMPLE" "$(wc -l <"$SAMPLE")"

rm -f "$ZIP"
(cd "$STAGE" && zip -X -9 -q "$ZIP" csv-reader.exe README.md sample.csv)
rm -rf "$REPO_ROOT/dist/.stage"

info "3/3 自检 zip 内容"
ENTRIES="$(unzip -Z1 "$ZIP" | sort)"
EXPECTED="$(printf '%s\n' README.md csv-reader.exe sample.csv | sort)"
[[ "$ENTRIES" == "$EXPECTED" ]] || die "zip 内容与预期不符：
$ENTRIES"
for bad in .git target/ samples/real- .bak-; do
  if grep -qF -- "$bad" <<<"$ENTRIES"; then
    die "zip 里出现禁止内容：$bad"
  fi
done

printf 'zip：%s（%s）\n' "$ZIP" "$(du -h "$ZIP" | cut -f1)"
unzip -l "$ZIP"
