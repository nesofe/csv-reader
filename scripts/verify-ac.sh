#!/usr/bin/env bash
# 发布门禁：在 Linux 上用原生 debug 二进制跑 15 条 CLI 验收检查。
#
# 为什么要它：docs/RELEASE.md 要求「66 条 AC 全绿才能发布」，但这 15 条此前只存在于
# 各人的一次性命令里，不可重复、不可复算。这里固化成脚本，可进 CI / 打包前门禁。
#
# 三条纪律：
#   1. 样本全部在 mktemp -d 里现造，不依赖 /tmp 残留；写回类检查只动临时副本；
#   2. 每项检查都用命令的真实退出码（`$?`）判断，不解析 stdout 猜；
#   3. 失败即 exit 1；root 下只读权限不生效，两条只读检查记为「跳过」，不算通过。
#
# 输出格式固定：
#   [通过] info 正常 → 0
#   [失败] info 不存在 → 期望 2 实得 0
#   [跳过] 以 root 运行，只读权限不生效
#   通过 15 / 失败 0
#
# 15 条的构成（对应 docs/AC-LEDGER.md 的「lead 独立复验记录」）：
#   info 正常/不存在/.png/损坏 xlsx（4）、set 越界/地址格式错/只读目录/只读文件（4）、
#   GBK/引号内换行/空文件（3）、set 写盘+bak/append 写盘/selftest（3）、--json ASCII（1）。
#   「set 只读文件」是为了用上只读文件样本补足 15 条；「set 写盘」同时断言退出码与 .bak。
#
# 用法：bash scripts/verify-ac.sh   （在任意 worktree 里跑都行；依赖 iconv 与 zip）
set -uo pipefail

. "$(dirname "${BASH_SOURCE[0]}")/_env.sh" || { printf '无法定位仓库根\n' >&2; exit 1; }
cd "$REPO_ROOT" || exit 1

TMP="$(mktemp -d "${TMPDIR:-/tmp}/csv-reader-ac.XXXXXX")" || {
  printf '无法创建临时目录\n' >&2
  exit 1
}
cleanup() {
  if [[ -n "${TMP:-}" && -d "$TMP" ]]; then
    # 只读目录里若还有文件，先恢复写权限，否则 rm 会失败。
    chmod -R u+rwX "$TMP" 2>/dev/null || true
    rm -rf "$TMP"
  fi
}
trap cleanup EXIT INT TERM

PASS=0
FAIL=0
SKIP=0
pass() { PASS=$((PASS + 1)); printf '[通过] %s → %s\n' "$1" "$2"; }
fail() { FAIL=$((FAIL + 1)); printf '[失败] %s → 期望 %s 实得 %s\n' "$1" "$2" "$3"; }
skip() { SKIP=$((SKIP + 1)); printf '[跳过] %s\n' "$1"; }
# 退出码类断言：期望值与实得值都打印出来，失败时肉眼可定位。
check_rc() {
  local name="$1" want="$2" got="$3"
  if [[ "$got" == "$want" ]]; then pass "$name" "$got"; else fail "$name" "$want" "$got"; fi
}
# 内容类断言：用于 GBK 识别、行数、JSON 字符集这类不能只看退出码的项。
check_eq() {
  local name="$1" want="$2" got="$3"
  if [[ "$got" == "$want" ]]; then pass "$name" "$got"; else fail "$name" "$want" "$got"; fi
}

# ---------- 1. 构建被测二进制（原生 debug，不进 dist） ----------
if ! cargo build --bin csv-reader >"$TMP/build.log" 2>&1; then
  printf '[失败] cargo build\n' 
  tail -20 "$TMP/build.log" >&2
  printf '通过 %s / 失败 1\n' "$PASS"
  exit 1
fi
BIN="${CARGO_TARGET_DIR:-$REPO_ROOT/target}/debug/csv-reader"
if [[ ! -x "$BIN" ]]; then
  printf '[失败] 找不到构建产物 %s\n' "$BIN"
  printf '通过 %s / 失败 1\n' "$PASS"
  exit 1
fi
# 复算用：标明这次门禁跑的是哪个 commit 的二进制（写 stderr，不打乱 stdout 的固定格式）。
# 在旧 checkout 里跑会构建出旧二进制，这一行能让人一眼看出测的不是目标版本。
HEAD_SHA="$(git -C "$REPO_ROOT" rev-parse --short HEAD 2>/dev/null || echo unknown)"
BIN_MTIME="$(stat -c '%y' "$BIN" 2>/dev/null | cut -d. -f1 || echo unknown)"
printf '[目标] commit %s · 二进制 %s（构建于 %s）\n' "$HEAD_SHA" "$BIN" "$BIN_MTIME" >&2


# ---------- 2. 现造样本（全部在 TMP 里，不碰仓库） ----------
# 普通 CSV：表头 + 2 数据行、3 列，够做越界与写回检查。
printf '姓名,城市,金额\n张三,北京,100\n李四,上海,200\n' >"$TMP/base.csv"
# GBK：用 iconv 从 UTF-8 转，保证是真 GBK 字节而不是伪装。
printf '姓名,城市,金额\n张三,北京,100\n' | iconv -f UTF-8 -t GBK >"$TMP/gbk.csv"
# 引号内换行：一行数据里含换行，正确的解析结果应是 2 行（表头 + 1 行数据）。
printf 'col1,col2\n"第一行\n第二行",b\n' >"$TMP/quoted.csv"
# 空文件：0 字节。
: >"$TMP/empty.csv"
# 不支持的格式：扩展名 .png。
printf '\x89PNG\r\n\x1a\nnot-a-real-png' >"$TMP/bad.png"
# 损坏 xlsx：合法 ZIP 外壳 + 坏 XML（不是「根本不是 zip」那种一眼假）。
mkdir -p "$TMP/xlsx-src/xl"
printf '<?xml version="1.0"?><workbook><broken' >"$TMP/xlsx-src/xl/workbook.xml"
(cd "$TMP/xlsx-src" && zip -q "$TMP/broken.xlsx" xl/workbook.xml) || {
  printf '[失败] 无法用 zip 构造损坏 xlsx\n'
  printf '通过 %s / 失败 1\n' "$PASS"
  exit 1
}
# 只读目录：目录 555、里面的文件正常 644（测目录权限）。
mkdir -p "$TMP/ro-dir"
cp "$TMP/base.csv" "$TMP/ro-dir/data.csv"
chmod 555 "$TMP/ro-dir"
# 只读文件：文件 444、目录可写（测文件权限）。
cp "$TMP/base.csv" "$TMP/ro-file.csv"
chmod 444 "$TMP/ro-file.csv"

IS_ROOT=0
[[ "$(id -u)" -eq 0 ]] && IS_ROOT=1

# ---------- 3. 逐项检查 ----------
# 1) info 正常 → 0
"$BIN" info "$TMP/base.csv" >"$TMP/info-base.out" 2>&1
check_rc "info 正常" 0 "$?"

# 2) info 不存在 → 2
"$BIN" info "$TMP/nonexistent.csv" >/dev/null 2>&1
check_rc "info 不存在" 2 "$?"

# 3) info .png → 3
"$BIN" info "$TMP/bad.png" >/dev/null 2>&1
check_rc "info .png" 3 "$?"

# 4) info 损坏 xlsx → 3
"$BIN" info "$TMP/broken.xlsx" >/dev/null 2>&1
check_rc "info 损坏 xlsx" 3 "$?"

# 5) set 地址越界 → 4（base.csv 只有 3 行）
"$BIN" set "$TMP/base.csv" --cell A5=x >/dev/null 2>&1
check_rc "set 地址越界" 4 "$?"

# 6) set 地址格式错 → 1（列字母后置）
"$BIN" set "$TMP/base.csv" --cell 1A=x >/dev/null 2>&1
check_rc "set 地址格式错" 1 "$?"

# 7) set 只读目录 → 5（root 下权限不生效，跳过）
if [[ "$IS_ROOT" -eq 1 ]]; then
  skip "以 root 运行，只读权限不生效"
else
  "$BIN" set "$TMP/ro-dir/data.csv" --cell A2=x >/dev/null 2>&1
  check_rc "set 只读目录" 5 "$?"
  chmod 755 "$TMP/ro-dir"
fi

# 8) set 只读文件 → 5（同上）
if [[ "$IS_ROOT" -eq 1 ]]; then
  skip "以 root 运行，只读权限不生效"
else
  "$BIN" set "$TMP/ro-file.csv" --cell A2=x >/dev/null 2>&1
  check_rc "set 只读文件" 5 "$?"
  chmod 644 "$TMP/ro-file.csv"
fi

# 9) GBK 文件被识别为 GBK（看 info 的「编码」行）
"$BIN" info "$TMP/gbk.csv" >"$TMP/info-gbk.out" 2>&1
check_eq "GBK 文件被识别为 GBK" "GBK" \
  "$(sed -n 's/^编码: //p' "$TMP/info-gbk.out" | head -1)"

# 10) 引号内换行不拆成两行（应为 2 行：表头 + 1）
"$BIN" info "$TMP/quoted.csv" >"$TMP/info-quoted.out" 2>&1
check_eq "引号内换行不拆成两行（行数）" "2" \
  "$(sed -n 's/^行数: //p' "$TMP/info-quoted.out" | head -1)"

# 11) 空文件 → 3
"$BIN" info "$TMP/empty.csv" >/dev/null 2>&1
check_rc "空文件" 3 "$?"

# 12) set 写盘 → 0、生成 .bak，且回读值正确（在临时副本上写，不动样本）
cp "$TMP/base.csv" "$TMP/write.csv"
"$BIN" set "$TMP/write.csv" --cell A2=王五 >/dev/null 2>&1
rc=$?
if compgen -G "$TMP/write.csv.bak-*" >/dev/null; then
  bak="已生成"
else
  bak="未生成"
fi
# 再用 dry-run 从文件里读回当前值（dry-run 不写盘），确认落盘的确实是新值。
"$BIN" set "$TMP/write.csv" --cell A2=__probe__ --dry-run >"$TMP/write-probe.out" 2>&1
back="$(sed -n 's/^  原值: //p' "$TMP/write-probe.out" | head -1 | tr -d '"')"
if [[ "$rc" -eq 0 && "$bak" == "已生成" && "$back" == "王五" ]]; then
  pass "set 写盘" "0 且 .bak 已生成（回读 A2=王五）"
else
  fail "set 写盘" "0 且 .bak 已生成（回读 A2=王五）" "rc=$rc .bak $bak 回读 A2=${back:-空}"
fi

# 13) append 写盘 → 0，且行数 +1（base.csv 3 行 → 4 行）
cp "$TMP/base.csv" "$TMP/append.csv"
"$BIN" append "$TMP/append.csv" --row "赵六,广州,300" >/dev/null 2>&1
rc=$?
"$BIN" info "$TMP/append.csv" >"$TMP/append-info.out" 2>&1
rows_after="$(sed -n 's/^行数: //p' "$TMP/append-info.out" | head -1)"
if [[ "$rc" -eq 0 && "$rows_after" == "4" ]]; then
  pass "append 写盘" "0 且行数 3→4"
else
  fail "append 写盘" "0 且行数 3→4" "rc=$rc 行数=${rows_after:-空}"
fi

# 14) selftest → 0
"$BIN" selftest >/dev/null 2>&1
check_rc "selftest" 0 "$?"

# 15) --json 输出纯 ASCII（非 ASCII 必须 \uXXXX 转义）
"$BIN" info "$TMP/gbk.csv" --json >"$TMP/info.json" 2>&1
if LC_ALL=C grep -q '[^ -~]' "$TMP/info.json"; then
  json_kind="含非 ASCII"
else
  json_kind="纯 ASCII"
fi
check_eq "--json 输出纯 ASCII" "纯 ASCII" "$json_kind"

# ---------- 4. 汇总 ----------
if [[ "$SKIP" -gt 0 ]]; then
  printf '通过 %s / 失败 %s / 跳过 %s\n' "$PASS" "$FAIL" "$SKIP"
else
  printf '通过 %s / 失败 %s\n' "$PASS" "$FAIL"
fi
[[ "$FAIL" -eq 0 ]] || exit 1
exit 0
