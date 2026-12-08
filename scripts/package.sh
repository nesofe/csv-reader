#!/usr/bin/env bash
# 打 Windows 绿色包：dist/csv-reader-<版本>-win64.zip
# 内容只有三个文件：csv-reader.exe / README.md / sample.csv（10 万行生成样本）。
# 绝不包含 .git、target/、真实样本、*.bak-*。
#
# 样本路径与内容校验全部写死，不接受任何环境变量覆盖：
# 这是唯一会把数据发到公开渠道的脚本，来源一旦可覆盖，误把真实业务数据
# 打成 sample.csv 就不可撤回。改样本只能改本文件并重新审查。
#
# 用法：bash scripts/package.sh
set -euo pipefail

. "$(dirname "${BASH_SOURCE[0]}")/_env.sh"
cd "$REPO_ROOT"

VER="$(sed -n 's/^version *= *"\([^"]*\)".*/\1/p' Cargo.toml | head -1)"
[[ -n "$VER" ]] || die "Cargo.toml 里读不到 version"

# --- 样本：路径写死 + 内容特征校验 ---
SAMPLE="/home/maomao/git-workspace/csv-reader-spike/data/big-100k.csv"
[[ -f "$SAMPLE" ]] || die "样本文件不存在：$SAMPLE"
SAMPLE_LINES="$(wc -l <"$SAMPLE")"
[[ "$SAMPLE_LINES" -eq 100001 ]] \
  || die "样本行数应为 100001（表头 + 10 万数据行），实际 $SAMPLE_LINES：$SAMPLE"
grep -q '用户' "$SAMPLE" \
  || die "样本缺少生成脚本特征字段「用户」，不像 10 万行生成样本，拒绝打包：$SAMPLE"
SAMPLE_SHA="$(sha256sum "$SAMPLE" | awk '{print $1}')"
printf '样本：%s（%s 行，sha256 %s）\n' "$SAMPLE" "$SAMPLE_LINES" "$SAMPLE_SHA"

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
# 条目名对不代表内容对：再把包内 sample.csv 的字节和源样本对一遍。
ZIP_SAMPLE_SHA="$(unzip -p "$ZIP" sample.csv | sha256sum | awk '{print $1}')"
[[ "$ZIP_SAMPLE_SHA" == "$SAMPLE_SHA" ]] \
  || die "zip 内 sample.csv 与源样本不一致（$ZIP_SAMPLE_SHA != $SAMPLE_SHA）"

printf 'zip：%s（%s）\n' "$ZIP" "$(du -h "$ZIP" | cut -f1)"
unzip -l "$ZIP"
