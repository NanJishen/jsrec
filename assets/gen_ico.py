#!/usr/bin/env python3
"""由 jsrec.svg 生成 jsrec.ico。

注意：小尺寸（<256）必须用 32 位 BMP(DIB) 帧，只有 256 才用 PNG 压缩。
Pillow 的 ICO 写入器会把所有尺寸都存成 PNG，Windows 在托盘 / 标题栏等小图标场景下会显示成空白。

依赖：rsvg-convert（librsvg）、Pillow。用法：python3 assets/gen_ico.py
"""
import io
import struct
import subprocess
from pathlib import Path

from PIL import Image

HERE = Path(__file__).parent
SIZES = [16, 20, 24, 32, 40, 48, 64, 128, 256]


def render(size: int) -> Image.Image:
    png = subprocess.run(
        ["rsvg-convert", "-w", str(size), "-h", str(size), str(HERE / "jsrec.svg")], check=True, capture_output=True
    ).stdout
    return Image.open(io.BytesIO(png)).convert("RGBA")


def dib(img: Image.Image) -> bytes:
    w, h = img.size
    header = struct.pack("<IiiHHIIiiII", 40, w, h * 2, 1, 32, 0, w * h * 4, 0, 0, 0, 0)
    px = img.load()
    rows = []
    for y in range(h - 1, -1, -1):  # 自下而上
        rows.append(b"".join(struct.pack("<BBBB", px[x, y][2], px[x, y][1], px[x, y][0], px[x, y][3]) for x in range(w)))
    mask = b"\x00" * (((w + 31) // 32) * 4 * h)  # AND 掩码全 0（透明度由 alpha 通道决定）
    return header + b"".join(rows) + mask


def png(img: Image.Image) -> bytes:
    buf = io.BytesIO()
    img.save(buf, "PNG")
    return buf.getvalue()


frames = [(s, png(render(s)) if s >= 256 else dib(render(s))) for s in SIZES]
out = struct.pack("<HHH", 0, 1, len(frames))
offset = 6 + 16 * len(frames)
for s, data in frames:
    out += struct.pack("<BBBBHHII", 0 if s >= 256 else s, 0 if s >= 256 else s, 0, 0, 1, 32, len(data), offset)
    offset += len(data)
out += b"".join(d for _, d in frames)
(HERE / "jsrec.ico").write_bytes(out)
print(f"wrote jsrec.ico: {len(out)} bytes, {len(frames)} frames")
