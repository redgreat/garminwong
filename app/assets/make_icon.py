#!/usr/bin/env python3
"""生成 GarminWong 桌面客户端的应用图标（纯标准库，无需 Pillow）。

产出：
- app/assets/icon.png       1024x1024 主图（打包 macOS ICNS 的源）
- app/assets/icon256.png     256x256 托盘 / 窗口图标
- app/assets/icon.ico        Windows 多尺寸图标（16/32/48/64/128/256）

设计：macOS 风格圆角方形（squircle）深蓝渐变底 + 青色「活动环」+ 中心向上的抽取箭头，
中心小圆点表示同步进度。用解析式有符号距离场（SDF）做抗锯齿，输出干净锐利。

用法：
    python3 app/assets/make_icon.py
"""

import math
import os
import struct
import zlib

SIZE = 1024
OUT_DIR = os.path.dirname(os.path.abspath(__file__))

# ---- 配色 ------------------------------------------------------------------
BG_TOP = (0x14, 0x2E, 0x4C)
BG_BOTTOM = (0x07, 0x12, 0x20)
GLOW = (0x1D, 0x4E, 0xD8)
GLOW_ALPHA = 0.30
TRACK = (0x14, 0x30, 0x4E)
ARC_FROM = (0x22, 0xD3, 0xEE)   # 青
ARC_TO = (0x38, 0xBD, 0xF8)     # 蓝
ARROW = (0xF0, 0xF9, 0xFF)
DOT = (0x7D, 0xD3, 0xFC)


# ---- PNG 编码 --------------------------------------------------------------
def write_png(path, width, height, pixels):
    """pixels: bytearray RGBA, 长度 = width*height*4"""
    raw = bytearray()
    stride = width * 4
    for y in range(height):
        raw.append(0)  # filter type 0 (None)
        raw.extend(pixels[y * stride:(y + 1) * stride])

    def chunk(tag, data):
        out = struct.pack(">I", len(data)) + tag + data
        return out + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)

    png = b"\x89PNG\r\n\x1a\n"
    png += chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0))
    png += chunk(b"IDAT", zlib.compress(bytes(raw), 9))
    png += chunk(b"IEND", b"")
    with open(path, "wb") as fh:
        fh.write(png)


def write_ico(path, frames):
    """frames: [(size, png_bytes), ...]，PNG 负载的 ICO（Vista+ 支持）"""
    count = len(frames)
    header = struct.pack("<HHH", 0, 1, count)
    offset = 6 + 16 * count
    entries = bytearray()
    data = bytearray()
    for size, blob in frames:
        dim = 0 if size >= 256 else size
        entries += struct.pack("<BBBBHHII", dim, dim, 0, 0, 1, 32, len(blob), offset)
        data += blob
        offset += len(blob)
    with open(path, "wb") as fh:
        fh.write(header + bytes(entries) + bytes(data))


# ---- 几何工具 --------------------------------------------------------------
def smoothstep(edge0, edge1, x):
    """标准 smoothstep；edge0 > edge1 时同样适用（区间反向）。"""
    if edge1 == edge0:
        return 0.0 if x < edge0 else 1.0
    t = (x - edge0) / (edge1 - edge0)
    if t < 0.0:
        t = 0.0
    elif t > 1.0:
        t = 1.0
    return t * t * (3.0 - 2.0 * t)


def coverage(distance, feather=1.0):
    """SDF -> 覆盖率（线性羽化，1px 抗锯齿；distance<0 在形状内部）"""
    v = 0.5 - distance / feather
    return 0.0 if v < 0.0 else (1.0 if v > 1.0 else v)


def sd_round_rect(px, py, cx, cy, half_w, half_h, radius):
    qx = abs(px - cx) - (half_w - radius)
    qy = abs(py - cy) - (half_h - radius)
    ax = max(qx, 0.0)
    ay = max(qy, 0.0)
    return math.hypot(ax, ay) + min(max(qx, qy), 0.0) - radius


def sd_circle(px, py, cx, cy, radius):
    return math.hypot(px - cx, py - cy) - radius


def sd_convex_polygon(px, py, verts):
    """凸多边形有符号距离（内部为负）。法线统一取「背离质心」方向。"""
    n = len(verts)
    cx = sum(v[0] for v in verts) / n
    cy = sum(v[1] for v in verts) / n
    d = -float("inf")
    for i in range(n):
        ax, ay = verts[i]
        bx, by = verts[(i + 1) % n]
        ex, ey = bx - ax, by - ay
        ln = math.hypot(ex, ey)
        if ln == 0.0:
            continue
        nx, ny = ey / ln, -ex / ln
        if nx * (cx - ax) + ny * (cy - ay) > 0:  # 法线指向内部，翻转
            nx, ny = -nx, -ny
        v = (px - ax) * nx + (py - ay) * ny
        if v > d:
            d = v
    return d


def sd_segment(px, py, ax, ay, bx, by):
    vx, vy = bx - ax, by - ay
    wx, wy = px - ax, py - ay
    denom = vx * vx + vy * vy
    t = 0.0 if denom == 0 else (wx * vx + wy * vy) / denom
    t = 0.0 if t < 0.0 else (1.0 if t > 1.0 else t)
    return math.hypot(wx - vx * t, wy - vy * t)


def polar(cx, cy, px, py):
    return math.atan2(py - cy, px - cx), math.hypot(px - cx, py - cy)


def angle_in_range(theta, start, end):
    """start/end 为弧度，逆时针从 start 到 end（跨度 <= 2pi）"""
    span = (end - start) % (2.0 * math.pi)
    offset = (theta - start) % (2.0 * math.pi)
    return offset <= span, offset, span


def mix(c1, c2, t):
    return (
        c1[0] + (c2[0] - c1[0]) * t,
        c1[1] + (c2[1] - c1[1]) * t,
        c1[2] + (c2[2] - c1[2]) * t,
    )


def over(dst, src, alpha):
    """src over dst，alpha in [0,1]"""
    return (
        src[0] * alpha + dst[0] * (1.0 - alpha),
        src[1] * alpha + dst[1] * (1.0 - alpha),
        src[2] * alpha + dst[2] * (1.0 - alpha),
    )


# ---- 主渲染 ----------------------------------------------------------------
def render(size=SIZE):
    s = size / float(SIZE)
    cx = cy = SIZE / 2.0

    # 圆角方形背景（squircle 比例 22.37%）
    bg_half = SIZE / 2.0 - 4.0
    bg_radius = bg_half * 0.4472

    # 活动环
    ring_outer = 300.0
    ring_thickness = 78.0
    ring_mid = ring_outer - ring_thickness / 2.0
    # 缺口放在右下（约 4~5 点方向），起点 60° 逆时针到 300°
    arc_start = math.radians(60.0)
    arc_end = math.radians(300.0)
    arc_span = (arc_end - arc_start) % (2.0 * math.pi)
    cap_start = (cx + ring_mid * math.cos(arc_start), cy + ring_mid * math.sin(arc_start))
    cap_end = (cx + ring_mid * math.cos(arc_end), cy + ring_mid * math.sin(arc_end))

    # 中心箭头（向上）
    arrow_half_w = 30.0
    arrow_y_top = 470.0
    arrow_y_bottom = 604.0
    arrow_mid_y = (arrow_y_top + arrow_y_bottom) / 2.0
    arrow_half_h = (arrow_y_bottom - arrow_y_top) / 2.0
    tri_verts = [(cx, 352.0), (cx - 132.0, 516.0), (cx + 132.0, 516.0)]
    dot_r = 28.0

    glow_cx, glow_cy = cx - 120.0, cy - 190.0
    glow_r = 620.0

    buf = bytearray(size * size * 4)
    idx = 0
    for y in range(size):
        py = y + 0.5
        for x in range(size):
            px = x + 0.5

            # 背景圆角方形
            d_bg = sd_round_rect(px, py, cx, cy, bg_half, bg_half, bg_radius)
            a_bg = coverage(d_bg)
            if a_bg <= 0.0:
                idx += 4
                continue

            # 竖直渐变 + 斜向光晕
            t = py / SIZE
            color = mix(BG_TOP, BG_BOTTOM, smoothstep(0.0, 1.0, t * 0.85 + 0.05))
            gd = math.hypot(px - glow_cx, py - glow_cy)
            glow_a = GLOW_ALPHA * (1.0 - smoothstep(0.0, glow_r, gd))
            if glow_a > 0:
                color = over(color, GLOW, glow_a)

            # 环轨道
            d_track = abs(math.hypot(px - cx, py - cy) - ring_mid) - ring_thickness / 2.0
            a_track = coverage(d_track) * a_bg
            if a_track > 0:
                color = over(color, TRACK, a_track)

            # 环弧线（圆头）
            theta, r = polar(cx, cy, px, py)
            inside, offset, span = angle_in_range(theta, arc_start, arc_end)
            if inside:
                d_arc = abs(r - ring_mid) - ring_thickness / 2.0
            else:
                d_arc = min(
                    math.hypot(px - cap_start[0], py - cap_start[1]),
                    math.hypot(px - cap_end[0], py - cap_end[1]),
                ) - ring_thickness / 2.0
            a_arc = coverage(d_arc)
            if a_arc > 0:
                grad_t = smoothstep(0.0, 1.0, offset / span if span else 0.0)
                color = over(color, mix(ARC_FROM, ARC_TO, grad_t), a_arc)

            # 中心箭头（圆角矩形杆 + 三角头，取并集）
            d_shaft = sd_round_rect(px, py, cx, arrow_mid_y, arrow_half_w, arrow_half_h, 14.0)
            d_tri = sd_convex_polygon(px, py, tri_verts)
            d_arrow = min(d_shaft, d_tri)
            a_arrow = coverage(d_arrow)
            if a_arrow > 0:
                color = over(color, ARROW, a_arrow)

            # 弧线末端圆点
            d_dot = sd_circle(px, py, cap_end[0], cap_end[1], dot_r)
            a_dot = coverage(d_dot)
            if a_dot > 0:
                color = over(color, DOT, a_dot)

            r8 = [max(0, min(255, int(round(v)))) for v in color]
            buf[idx] = r8[0]
            buf[idx + 1] = r8[1]
            buf[idx + 2] = r8[2]
            buf[idx + 3] = int(round(a_bg * 255))
            idx += 4
    return buf


def downscale(buf, src_size, dst_size):
    """盒式滤波缩放（RGBA，premultiplied 处理以免边缘发黑）"""
    ratio = src_size / float(dst_size)
    out = bytearray(dst_size * dst_size * 4)
    for y in range(dst_size):
        y0, y1 = int(y * ratio), max(int(y * ratio) + 1, int((y + 1) * ratio))
        for x in range(dst_size):
            x0, x1 = int(x * ratio), max(int(x * ratio) + 1, int((x + 1) * ratio))
            r = g = b = a = 0.0
            n = 0
            for sy in range(y0, min(y1, src_size)):
                base = sy * src_size * 4
                for sx in range(x0, min(x1, src_size)):
                    i = base + sx * 4
                    av = buf[i + 3] / 255.0
                    r += buf[i] * av
                    g += buf[i + 1] * av
                    b += buf[i + 2] * av
                    a += av
                    n += 1
            if n == 0:
                continue
            o = (y * dst_size + x) * 4
            if a > 0:
                out[o] = max(0, min(255, int(round(r / a))))
                out[o + 1] = max(0, min(255, int(round(g / a))))
                out[o + 2] = max(0, min(255, int(round(b / a))))
            out[o + 3] = max(0, min(255, int(round(a / n * 255))))
    return out


def png_bytes(width, height, buf):
    import io
    raw = bytearray()
    stride = width * 4
    for y in range(height):
        raw.append(0)
        raw.extend(buf[y * stride:(y + 1) * stride])

    def chunk(tag, data):
        out = struct.pack(">I", len(data)) + tag + data
        return out + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)

    out = b"\x89PNG\r\n\x1a\n"
    out += chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0))
    out += chunk(b"IDAT", zlib.compress(bytes(raw), 9))
    out += chunk(b"IEND", b"")
    return out


def main():
    print("渲染主图 %dx%d ..." % (SIZE, SIZE))
    master = render(SIZE)
    master_path = os.path.join(OUT_DIR, "icon.png")
    write_png(master_path, SIZE, SIZE, master)
    print("  ->", master_path)

    icon256 = downscale(master, SIZE, 256)
    p256 = os.path.join(OUT_DIR, "icon256.png")
    write_png(p256, 256, 256, icon256)
    print("  ->", p256)

    frames = []
    for s in (16, 32, 48, 64, 128, 256):
        buf = icon256 if s == 256 else downscale(master, SIZE, s)
        frames.append((s, png_bytes(s, s, buf)))
    ico_path = os.path.join(OUT_DIR, "icon.ico")
    write_ico(ico_path, frames)
    print("  ->", ico_path)


if __name__ == "__main__":
    main()
