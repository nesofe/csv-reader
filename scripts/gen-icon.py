#!/usr/bin/env python3
"""生成 assets/icon.ico（只用 Python 标准库，可复现：python3 scripts/gen-icon.py）。

图案：深绿圆角方块 + 白色表格。表头浅绿，三列三行格线。4x 超采样抗锯齿。
16/32/48 写成 32bpp BMP 条目，256 写成 PNG 条目（Vista 起支持）。

暂未嵌进 exe：那需要 winres / embed-resource 这类构建依赖（见 docs/DECISIONS 或群聊记录）。
"""

import struct
import sys
import zlib
from pathlib import Path

# 配色
BG = (0x2E, 0x7D, 0x32, 255)        # 纯色底：中绿
PANEL = (0xFF, 0xFF, 0xFF, 255)     # 表格底：白
HEADER = (0xA5, 0xD6, 0xA7, 255)    # 表头：浅绿
GRID = (0x1B, 0x5E, 0x20, 255)      # 格线：深绿

# 归一化布局
BG_R = 0.20                  # 圆角半径（占边长比例）
PX0, PY0, PX1, PY1 = 0.14, 0.17, 0.86, 0.83   # 表格面板
PANEL_R = 0.06
HEADER_H = 0.26              # 表头占面板高度的比例

SS = 4                       # 超采样倍数

SIZES = (16, 32, 48, 256)


def inside_round_rect(x, y, x0, y0, x1, y1, r):
    if not (x0 <= x <= x1 and y0 <= y <= y1):
        return False
    cx = min(max(x, x0 + r), x1 - r)
    cy = min(max(y, y0 + r), y1 - r)
    return (x - cx) ** 2 + (y - cy) ** 2 <= r * r


def render(size):
    """返回 (w, h, RGBA bytes)，按行主序。"""
    ss = size * SS
    f = float(ss)
    # 用像素坐标 [0, ss] 的归一化坐标
    bg_r = BG_R
    x0, y0, x1, y1 = PX0 * f, PY0 * f, PX1 * f, PY1 * f
    panel_r = PANEL_R * f
    header_y = y0 + (y1 - y0) * HEADER_H
    stroke = max(1.0, ss * 0.012)      # 线宽（像素），小图标至少 1px（在 ss 尺度上）
    half = stroke / 2.0

    # 格线坐标：3 列、表头 + 3 行数据（即表头下再 2 条内线）
    v_lines = [x0 + (x1 - x0) * k / 3.0 for k in (1, 2)]
    body_h = y1 - header_y
    h_lines = [header_y] + [header_y + body_h * k / 3.0 for k in (1, 2)]

    rows = []
    for py in range(ss):
        y = py + 0.5
        row = bytearray()
        for px in range(ss):
            x = px + 0.5
            if not inside_round_rect(x, y, 0.0, 0.0, f, f, bg_r * f):
                row += b"\x00\x00\x00\x00"
                continue
            if not inside_round_rect(x, y, x0, y0, x1, y1, panel_r):
                row += bytes(BG)
                continue
            # 面板内先看格线
            on_line = any(abs(x - c) <= half for c in v_lines) or any(
                abs(y - c) <= half for c in h_lines
            )
            if on_line:
                row += bytes(GRID)
            elif y < header_y:
                row += bytes(HEADER)
            else:
                row += bytes(PANEL)
        rows.append(bytes(row))

    # 4x 超采样盒式降采样
    out = bytearray()
    n = SS * SS
    for oy in range(size):
        for ox in range(size):
            r = g = b = a = 0
            for dy in range(SS):
                src = rows[oy * SS + dy]
                base = (ox * SS) * 4
                for dx in range(SS):
                    i = base + dx * 4
                    r += src[i]
                    g += src[i + 1]
                    b += src[i + 2]
                    a += src[i + 3]
            out += bytes((r // n, g // n, b // n, a // n))
    return size, size, bytes(out)


def bmp_entry(size, rgba):
    """32bpp BMP 条目（DIB 头 + 自下而上的 XOR 位图 + 全 0 AND 掩码）。"""
    w = h = size
    stride = w * 4
    xor = bytearray()
    for y in range(h - 1, -1, -1):
        row = rgba[y * stride:(y + 1) * stride]
        # RGBA -> BGRA
        for i in range(0, stride, 4):
            xor += bytes((row[i + 2], row[i + 1], row[i], row[i + 3]))
    mask_stride = ((w + 31) // 32) * 4
    and_mask = b"\x00" * (mask_stride * h)
    header = struct.pack(
        "<IiiHHIIiiII", 40, w, h * 2, 1, 32, 0, len(xor) + len(and_mask), 0, 0, 0, 0
    )
    return header + bytes(xor) + and_mask


def png_entry(size, rgba):
    w = h = size
    raw = bytearray()
    stride = w * 4
    for y in range(h):
        raw += b"\x00" + rgba[y * stride:(y + 1) * stride]

    def chunk(tag, data):
        return (
            struct.pack(">I", len(data))
            + tag
            + data
            + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)
        )

    ihdr = struct.pack(">IIBBBBB", w, h, 8, 6, 0, 0, 0)
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", ihdr)
        + chunk(b"IDAT", zlib.compress(bytes(raw), 9))
        + chunk(b"IEND", b"")
    )


def main():
    repo = Path(__file__).resolve().parent.parent
    out = repo / "assets" / "icon.ico"
    out.parent.mkdir(parents=True, exist_ok=True)

    entries = []
    for size in SIZES:
        _, _, rgba = render(size)
        data = png_entry(size, rgba) if size >= 256 else bmp_entry(size, rgba)
        entries.append((size, data))

    header = struct.pack("<HHH", 0, 1, len(entries))
    offset = 6 + 16 * len(entries)
    dir_entries = bytearray()
    payload = bytearray()
    for size, data in entries:
        dim = 0 if size >= 256 else size
        dir_entries += struct.pack(
            "<BBBBHHII", dim, dim, 0, 0, 1, 32, len(data), offset
        )
        payload += data
        offset += len(data)

    out.write_bytes(header + bytes(dir_entries) + bytes(payload))
    print(f"写入 {out}（{out.stat().st_size} 字节，{len(entries)} 个尺寸：{', '.join(str(s) for s, _ in entries)}）")

    # 便于人工核对：把 256 PNG 条目原样导出
    if len(sys.argv) > 1:
        preview = Path(sys.argv[1])
        for size, data in entries:
            if size >= 256:
                preview.write_bytes(data)
                print(f"预览 PNG {preview}")


if __name__ == "__main__":
    main()
