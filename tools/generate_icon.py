#!/usr/bin/env python3
"""
Generates minimalist MyDaw Offline Installer icons using only Python stdlib:
  - assets/icon.ico       (multi-size Windows icon: 16, 32, 48, 64, 128, 256)
  - assets/icon.png       (512x512 master PNG for macOS .icns)
  - assets/icon_64.rgba   (64x64 raw RGBA for tao::window::Icon::from_rgba)
"""

import math
import struct
import zlib
from pathlib import Path


def dist_segment(px: float, py: float, ax: float, ay: float, bx: float, by: float) -> float:
    vx, vy = bx - ax, by - ay
    wx, wy = px - ax, py - ay
    c1 = wx * vx + wy * vy
    if c1 <= 0.0:
        return math.hypot(px - ax, py - ay)
    c2 = vx * vx + vy * vy
    if c2 <= c1:
        return math.hypot(px - bx, py - by)
    t = c1 / c2
    return math.hypot(px - (ax + t * vx), py - (ay + t * vy))


def sdf_rounded_box(px: float, py: float, half: float, radius: float) -> float:
    qx = abs(px) - (half - radius)
    qy = abs(py) - (half - radius)
    outside = math.hypot(max(qx, 0.0), max(qy, 0.0))
    inside = min(max(qx, qy), 0.0)
    return outside + inside - radius


def blend_over(dst: tuple[float, float, float, float], src: tuple[float, float, float, float]) -> tuple[float, float, float, float]:
    sr, sg, sb, sa = src
    dr, dg, db, da = dst
    out_a = sa + da * (1.0 - sa)
    if out_a <= 1e-6:
        return (0.0, 0.0, 0.0, 0.0)
    out_r = (sr * sa + dr * da * (1.0 - sa)) / out_a
    out_g = (sg * sa + dg * da * (1.0 - sa)) / out_a
    out_b = (sb * sa + db * da * (1.0 - sa)) / out_a
    return (out_r, out_g, out_b, out_a)


def sample_icon(u: float, v: float, aa: float) -> tuple[float, float, float, float]:
    """
    Evaluate icon color at normalized coordinates u, v in [-1, 1].
    Minimalist dark DaisyUI dim squircle with mint (#9FE88D) waveform emblem.
    """
    # Squircle body
    d_box = sdf_rounded_box(u, v, half=0.88, radius=0.28)

    if d_box > aa:
        return (0.0, 0.0, 0.0, 0.0)

    box_alpha = max(0.0, min(1.0, (aa - d_box) / (2.0 * aa)))

    # Subtle vertical dark gradient (#2C3340 top -> #1E232B bottom)
    t_grad = (v + 0.88) / 1.76
    t_grad = max(0.0, min(1.0, t_grad))
    bg_r = (0x2C * (1.0 - t_grad) + 0x1E * t_grad) / 255.0
    bg_g = (0x33 * (1.0 - t_grad) + 0x23 * t_grad) / 255.0
    bg_b = (0x40 * (1.0 - t_grad) + 0x2B * t_grad) / 255.0
    col = (bg_r, bg_g, bg_b, box_alpha)

    # Subtle inner mint rim border
    rim_dist = abs(d_box + 0.035)
    rim_w = 0.022
    if rim_dist < rim_w + aa:
        rim_a = max(0.0, min(1.0, (rim_w + aa - rim_dist) / (2.0 * aa))) * 0.42 * box_alpha
        col = blend_over(col, (0x9F / 255.0, 0xE8 / 255.0, 0x8D / 255.0, rim_a))

    # Minimalist waveform polyline (matches ui.html emblem)
    pts = [
        (-0.56, 0.04),
        (-0.34, 0.04),
        (-0.19, -0.36),
        (0.00, 0.40),
        (0.19, -0.22),
        (0.34, 0.04),
        (0.56, 0.04),
    ]
    d_wave = 1e9
    for i in range(len(pts) - 1):
        ax, ay = pts[i]
        bx, by = pts[i + 1]
        d_wave = min(d_wave, dist_segment(u, v, ax, ay, bx, by))

    # Soft subtle mint glow behind waveform
    if d_wave < 0.24:
        glow_a = ((1.0 - d_wave / 0.24) ** 2.2) * 0.22 * box_alpha
        col = blend_over(col, (0x9F / 255.0, 0xE8 / 255.0, 0x8D / 255.0, glow_a))

    # Crisp mint stroke
    stroke_r = 0.072
    if d_wave < stroke_r + aa:
        stroke_a = max(0.0, min(1.0, (stroke_r + aa - d_wave) / (2.0 * aa))) * box_alpha
        col = blend_over(col, (0x9F / 255.0, 0xE8 / 255.0, 0x8D / 255.0, stroke_a))

    return col


def render_rgba(size: int, ss: int = 3) -> bytes:
    out = bytearray(size * size * 4)
    idx = 0
    inv_ss2 = 1.0 / (ss * ss)
    aa = max(0.004, 1.8 / size)
    for y in range(size):
        for x in range(size):
            ar = ag = ab = aa_acc = 0.0
            for sy in range(ss):
                v = ((y + (sy + 0.5) / ss) / size) * 2.0 - 1.0
                for sx in range(ss):
                    u = ((x + (sx + 0.5) / ss) / size) * 2.0 - 1.0
                    r, g, b, a = sample_icon(u, v, aa)
                    ar += r * a
                    ag += g * a
                    ab += b * a
                    aa_acc += a
            aa_acc *= inv_ss2
            if aa_acc > 1e-6:
                r = min(1.0, (ar * inv_ss2) / aa_acc)
                g = min(1.0, (ag * inv_ss2) / aa_acc)
                b = min(1.0, (ab * inv_ss2) / aa_acc)
            else:
                r = g = b = 0.0
            out[idx] = int(round(r * 255))
            out[idx + 1] = int(round(g * 255))
            out[idx + 2] = int(round(b * 255))
            out[idx + 3] = int(round(min(1.0, aa_acc) * 255))
            idx += 4
    return bytes(out)


def encode_png(size: int, rgba: bytes) -> bytes:
    raw = bytearray()
    stride = size * 4
    for y in range(size):
        raw.append(0)
        raw.extend(rgba[y * stride : (y + 1) * stride])

    def chunk(tag: bytes, data: bytes) -> bytes:
        return (
            struct.pack(">I", len(data))
            + tag
            + data
            + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)
        )

    ihdr = struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0)
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", ihdr)
        + chunk(b"IDAT", zlib.compress(bytes(raw), 9))
        + chunk(b"IEND", b"")
    )


def build_ico(png_entries: list[tuple[int, bytes]]) -> bytes:
    count = len(png_entries)
    header = struct.pack("<HHH", 0, 1, count)
    dir_entries = bytearray()
    image_data = bytearray()
    offset = 6 + 16 * count
    for sz, png in png_entries:
        w = 0 if sz >= 256 else sz
        h = 0 if sz >= 256 else sz
        dir_entries.extend(struct.pack("<BBBBHHII", w, h, 0, 0, 1, 32, len(png), offset))
        image_data.extend(png)
        offset += len(png)
    return header + bytes(dir_entries) + bytes(image_data)


def main() -> None:
    root = Path(__file__).resolve().parent.parent
    assets = root / "assets"
    assets.mkdir(parents=True, exist_ok=True)

    # Multi-size ICO (16, 32, 48, 64, 128, 256)
    ico_sizes = [16, 32, 48, 64, 128, 256]
    png_entries = []
    rgba_64 = b""
    for sz in ico_sizes:
        ss = 4 if sz <= 64 else 2
        rgba = render_rgba(sz, ss=ss)
        if sz == 64:
            rgba_64 = rgba
        png_entries.append((sz, encode_png(sz, rgba)))

    (assets / "icon.ico").write_bytes(build_ico(png_entries))
    (assets / "icon_64.rgba").write_bytes(rgba_64)

    # 512x512 PNG for macOS .icns generation
    rgba_512 = render_rgba(512, ss=2)
    (assets / "icon.png").write_bytes(encode_png(512, rgba_512))
    print("Generated assets/icon.ico, assets/icon.png, assets/icon_64.rgba")


if __name__ == "__main__":
    main()
