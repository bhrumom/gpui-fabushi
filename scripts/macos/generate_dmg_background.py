#!/usr/bin/env python3
"""
scripts/macos/generate_dmg_background.py

Deterministically renders the Retina HiDPI macOS DMG installer background artwork
for Fabushi (`dmg_background.png` at 600x440 1x and `dmg_background@2x.png` at 1200x880 2x).

Design geometry (1x Finder coordinates):
- Window bounds: 600 x 448 pt (content viewport ~600 x 420 pt across macOS 13-26)
- Canvas image:  600 x 440 pt (seamless bottom tint from y=412..440 prevents seams across titlebar heights)
- Fabushi.app icon center:  (168, 196), icon_size = 118
- Applications icon center: (432, 196), icon_size = 118
- Curved drag arrow:        (236, 154) -> peak (300, 132) -> (364, 154)
"""

from __future__ import annotations

import argparse
import math
from pathlib import Path
from PIL import Image, ImageDraw, ImageFilter

CANVAS_W = 600
CANVAS_H = 440
SUPERSAMPLE = 4  # Render at 2400x1760 and downsample with Lanczos for crisp vector-like AA


def lerp(a: float, b: float, t: float) -> float:
    return a + (b - a) * t


def lerp_rgb(c1: tuple[int, int, int], c2: tuple[int, int, int], t: float) -> tuple[int, int, int]:
    t = max(0.0, min(1.0, t))
    return (
        int(round(lerp(c1[0], c2[0], t))),
        int(round(lerp(c1[1], c2[1], t))),
        int(round(lerp(c1[2], c2[2], t))),
    )


def make_pastel_background(w: int, h: int) -> Image.Image:
    """Creates a luminous, soft Fabushi sky-ice pastel background with subtle radial warmth."""
    # Render gradient at 1x then upscale smoothly for speed and buttery dithering-free blend
    gw, gh = CANVAS_W, CANVAS_H
    grad = Image.new("RGB", (gw, gh))
    px = grad.load()

    center_rgb = (244, 250, 255)   # luminous ice-white center (#F4FAFF)
    mid_rgb = (232, 244, 255)      # soft sky tint (#E8F4FF)
    edge_rgb = (224, 238, 253)     # gentle azure-pastel edge (#E0EEFD)

    cx, cy = gw * 0.50, gh * 0.44
    max_r = math.hypot(gw * 0.62, gh * 0.64)

    for y in range(gh):
        # Smoothly blend to uniform edge_rgb below y=412 so titlebar variance never causes a seam
        seam_t = max(0.0, min(1.0, (y - 395.0) / 30.0))
        for x in range(gw):
            d = math.hypot((x - cx) * 0.92, (y - cy) * 1.08) / max_r
            d = min(1.0, d)
            if d < 0.55:
                col = lerp_rgb(center_rgb, mid_rgb, d / 0.55)
            else:
                col = lerp_rgb(mid_rgb, edge_rgb, (d - 0.55) / 0.45)
            if seam_t > 0.0:
                col = lerp_rgb(col, edge_rgb, seam_t * 0.65)
            px[x, y] = col

    return grad.resize((w, h), Image.Resampling.BICUBIC).convert("RGBA")


def rotated_point(x: float, y: float, cx: float, cy: float, angle_deg: float) -> tuple[float, float]:
    rad = math.radians(angle_deg)
    dx, dy = x - cx, y - cy
    ca, sa = math.cos(rad), math.sin(rad)
    return (cx + dx * ca - dy * sa, cy + dx * sa + dy * ca)


def draw_rotated_ellipse(
    layer: Image.Image,
    cx: float,
    cy: float,
    rx: float,
    ry: float,
    angle_deg: float,
    fill: tuple[int, int, int, int],
    segments: int = 72,
) -> None:
    pts = []
    for i in range(segments):
        theta = (2.0 * math.pi * i) / segments
        px = cx + rx * math.cos(theta)
        py = cy + ry * math.sin(theta)
        pts.append(rotated_point(px, py, cx, cy, angle_deg))
    draw = ImageDraw.Draw(layer)
    draw.polygon(pts, fill=fill)


def draw_organic_blob(
    canvas: Image.Image,
    cx: float,
    cy: float,
    rx: float,
    ry: float,
    angle_deg: float,
    base_color: tuple[int, int, int],
    highlight_color: tuple[int, int, int],
    shadow_color: tuple[int, int, int],
    scale: int,
    *,
    wobble: float = 0.08,
    phase: float = 0.0,
    jelly_legs: bool = False,
    eye_dx: float = 0.0,
    eye_dy: float = 0.0,
    eye_scale: float = 1.0,
    smile: bool = False,
    sparks: list[tuple[float, float, float, float]] | None = None,
    spark_color: tuple[int, int, int] | None = None,
) -> None:
    """Draws a charming, glossy-pastel Fabushi mascot/companion blob with eyes and motion ticks."""
    s = scale
    scx, scy = cx * s, cy * s
    srx, sry = rx * s, ry * s

    # Build smooth closed organic silhouette
    pts: list[tuple[float, float]] = []
    steps = 120
    for i in range(steps):
        t = (2.0 * math.pi * i) / steps
        # Gentle plump dome top, slightly wider cute cheeks at bottom
        bottom_fullness = 1.0 + 0.10 * max(0.0, math.sin(t))
        r_mod = (
            1.0
            + wobble * math.sin(2.0 * t + phase)
            + (wobble * 0.45) * math.cos(3.0 * t - phase)
        )
        lx = srx * math.cos(t) * r_mod * bottom_fullness
        ly = sry * math.sin(t) * (1.0 - 0.06 * math.sin(t)) * r_mod
        pts.append(rotated_point(scx + lx, scy + ly, scx, scy, angle_deg))

    # Optional tiny cute jellyfish tentacles (echoing Fabushi's AppIcon)
    if jelly_legs:
        leg_layer = Image.new("RGBA", canvas.size, (0, 0, 0, 0))
        ldraw = ImageDraw.Draw(leg_layer)
        leg_col = (*shadow_color, 210)
        leg_w = max(2, int(round(min(rx, ry) * 0.14 * s)))
        for idx, frac in enumerate((-0.46, -0.16, 0.16, 0.46)):
            start = rotated_point(scx + srx * frac, scy + sry * 0.72, scx, scy, angle_deg)
            mid_bend = (-0.08 if idx < 2 else 0.08) * srx
            mid = rotated_point(scx + srx * frac + mid_bend, scy + sry * 1.15, scx, scy, angle_deg)
            end = rotated_point(scx + srx * frac + mid_bend * 0.4, scy + sry * 1.48, scx, scy, angle_deg)
            ldraw.line([start, mid, end], fill=leg_col, width=leg_w, joint="curve")
            for p in (mid, end):
                r = leg_w * 0.5
                ldraw.ellipse([p[0] - r, p[1] - r, p[0] + r, p[1] + r], fill=leg_col)
        canvas.alpha_composite(leg_layer)

    # Soft ambient drop shadow (use shadow RGB with alpha=0 to avoid black premultiply fringes)
    shadow_layer = Image.new("RGBA", canvas.size, (*shadow_color, 0))
    sdraw = ImageDraw.Draw(shadow_layer)
    shifted = [(px, py + 2.4 * s) for px, py in pts]
    sdraw.polygon(shifted, fill=(*shadow_color, 44))
    shadow_layer = shadow_layer.filter(ImageFilter.GaussianBlur(radius=3.4 * s))
    canvas.alpha_composite(shadow_layer)

    # Main body shape
    body_layer = Image.new("RGBA", canvas.size, (*base_color, 0))
    bdraw = ImageDraw.Draw(body_layer)
    bdraw.polygon(pts, fill=(*base_color, 255))

    # Inner luminous top-left pastel sheen (color-matched alpha=0 prevents muddy dark rings!)
    hl_layer = Image.new("RGBA", canvas.size, (*highlight_color, 0))
    hl_cx, hl_cy = rotated_point(scx - srx * 0.24, scy - sry * 0.28, scx, scy, angle_deg)
    hl_alpha = 140 if min(rx, ry) >= 24 else 95
    draw_rotated_ellipse(
        hl_layer,
        hl_cx,
        hl_cy,
        srx * 0.44,
        sry * 0.32,
        angle_deg - 15,
        (*highlight_color, hl_alpha),
    )
    hl_layer = hl_layer.filter(ImageFilter.GaussianBlur(radius=max(1.8, min(rx, ry) * 0.16) * s))
    # Mask highlight to body silhouette
    body_alpha = body_layer.getchannel("A")
    hl_masked = Image.new("RGBA", canvas.size, (*highlight_color, 0))
    hl_masked.paste(hl_layer, (0, 0), mask=body_alpha)
    body_layer.alpha_composite(hl_masked)

    # Tiny crisp specular pearl dot on bigger jellyfish companions
    if jelly_legs and min(rx, ry) >= 24:
        spec_cx, spec_cy = rotated_point(scx - srx * 0.40, scy - sry * 0.38, scx, scy, angle_deg)
        sr = max(2.0, min(rx, ry) * 0.08) * s
        ImageDraw.Draw(body_layer).ellipse(
            [spec_cx - sr, spec_cy - sr, spec_cx + sr, spec_cy + sr],
            fill=(255, 255, 255, 230),
        )

    # Cute expressive twin eyes (deep navy charcoal #131E32, matching Fabushi AppIcon eyes)
    eye_sep = srx * 0.27 * eye_scale
    eye_rx = max(2.2 * s, min(srx, sry) * 0.125 * eye_scale)
    eye_ry = eye_rx * 1.24
    eye_color = (20, 30, 50, 255)

    for side in (-1.0, 1.0):
        ex, ey = rotated_point(
            scx + eye_dx * s + side * eye_sep,
            scy + eye_dy * s,
            scx,
            scy,
            angle_deg,
        )
        draw_rotated_ellipse(body_layer, ex, ey, eye_rx, eye_ry, angle_deg, eye_color)
        # Tiny bright eye-catch sparkle
        if min(rx, ry) >= 16:
            cr = max(1.1 * s, eye_rx * 0.34)
            cx_dot, cy_dot = rotated_point(
                ex - eye_rx * 0.28,
                ey - eye_ry * 0.28,
                ex,
                ey,
                angle_deg,
            )
            ImageDraw.Draw(body_layer).ellipse(
                [cx_dot - cr, cy_dot - cr, cx_dot + cr, cy_dot + cr],
                fill=(255, 255, 255, 235),
            )

    # Optional cute subtle Fabushi smile
    if smile and min(rx, ry) >= 18:
        smile_pts = []
        sw = eye_sep * 0.62
        sh = eye_ry * 0.52
        for k in range(17):
            u = -1.0 + 2.0 * (k / 16.0)
            sx_l = scx + eye_dx * s + u * sw
            sy_l = scy + eye_dy * s + eye_ry * 1.35 + (1.0 - u * u) * sh
            smile_pts.append(rotated_point(sx_l, sy_l, scx, scy, angle_deg))
        stroke_w = max(2, int(round(eye_rx * 0.42)))
        ImageDraw.Draw(body_layer).line(smile_pts, fill=eye_color, width=stroke_w, joint="curve")

    canvas.alpha_composite(body_layer)

    # Playful motion/sparkle ticks next to companions (echoing OpenBot's cheerful little lines)
    if sparks:
        sc = spark_color or shadow_color
        spark_layer = Image.new("RGBA", canvas.size, (*sc, 0))
        sp_draw = ImageDraw.Draw(spark_layer)
        w_line = max(2, int(round(1.9 * s)))
        for x1, y1, x2, y2 in sparks:
            p1 = (x1 * s, y1 * s)
            p2 = (x2 * s, y2 * s)
            sp_draw.line([p1, p2], fill=(*sc, 215), width=w_line)
            r = w_line * 0.5
            for p in (p1, p2):
                sp_draw.ellipse([p[0] - r, p[1] - r, p[0] + r, p[1] + r], fill=(*sc, 215))
        canvas.alpha_composite(spark_layer)


def draw_bubble(
    canvas: Image.Image,
    cx: float,
    cy: float,
    r: float,
    scale: int,
    tint: tuple[int, int, int] = (147, 210, 255),
) -> None:
    """Draws a crisp translucent aquatic pearl bubble."""
    s = scale
    layer = Image.new("RGBA", canvas.size, (*tint, 0))
    draw = ImageDraw.Draw(layer)
    scx, scy, sr = cx * s, cy * s, r * s
    draw.ellipse(
        [scx - sr, scy - sr, scx + sr, scy + sr],
        fill=(*tint, 48),
        outline=(255, 255, 255, 175),
        width=max(1, int(round(1.3 * s))),
    )
    hr = sr * 0.26
    hx, hy = scx - sr * 0.32, scy - sr * 0.32
    draw.ellipse([hx - hr, hy - hr, hx + hr, hy + hr], fill=(255, 255, 255, 215))
    canvas.alpha_composite(layer)


def draw_curved_drag_arrow(canvas: Image.Image, scale: int) -> None:
    """
    Draws the iconic arched drag-to-Applications arrow between Fabushi (168, 196)
    and Applications (432, 196) — matching OpenBot's sleek curved blue-indigo arrow.
    """
    s = scale
    # Quadratic Bezier curve points in 1x coords
    p0 = (232.0, 156.0)
    p1 = (300.0, 127.0)
    p2 = (364.0, 154.0)

    def bezier(t: float) -> tuple[float, float]:
        mt = 1.0 - t
        x = mt * mt * p0[0] + 2 * mt * t * p1[0] + t * t * p2[0]
        y = mt * mt * p0[1] + 2 * mt * t * p1[1] + t * t * p2[1]
        return (x * s, y * s)

    # Tangent at t=1 for exact arrowhead angle
    tx = 2.0 * (p2[0] - p1[0])
    ty = 2.0 * (p2[1] - p1[1])
    tlen = math.hypot(tx, ty)
    ux, uy = tx / tlen, ty / tlen
    nx, ny = -uy, ux

    arrow_layer = Image.new("RGBA", canvas.size, (59, 130, 246, 0))
    draw = ImageDraw.Draw(arrow_layer)

    # Soft subtle sky glow behind arrow for depth
    glow_layer = Image.new("RGBA", canvas.size, (59, 130, 246, 0))
    gdraw = ImageDraw.Draw(glow_layer)
    curve_pts = [bezier(i / 80.0) for i in range(81)]
    gdraw.line(curve_pts, fill=(59, 130, 246, 48), width=max(2, int(round(5.0 * s))), joint="curve")
    glow_layer = glow_layer.filter(ImageFilter.GaussianBlur(radius=2.2 * s))
    canvas.alpha_composite(glow_layer)

    # Crisp smooth shaft (stop slightly short of tip so triangle head sits flush)
    shaft_pts = [bezier(i / 80.0) for i in range(77)]
    shaft_color = (59, 130, 246, 238)  # Fabushi crisp ocean blue (#3B82F6)
    shaft_w = max(2, int(round(2.1 * s)))
    draw.line(shaft_pts, fill=shaft_color, width=shaft_w, joint="curve")

    # Rounded start dot (clean subtle start cap)
    start_r = shaft_w * 0.5
    sx, sy = shaft_pts[0]
    draw.ellipse([sx - start_r, sy - start_r, sx + start_r, sy + start_r], fill=shaft_color)

    # Sleek tapered arrowhead at p2
    tip_x, tip_y = p2[0] * s + ux * 2.5 * s, p2[1] * s + uy * 2.5 * s
    head_len = 10.0 * s
    head_half_w = 4.8 * s
    notch_len = 7.6 * s
    base_left = (tip_x - ux * head_len + nx * head_half_w, tip_y - uy * head_len + ny * head_half_w)
    base_right = (tip_x - ux * head_len - nx * head_half_w, tip_y - uy * head_len - ny * head_half_w)
    base_notch = (tip_x - ux * notch_len, tip_y - uy * notch_len)
    draw.polygon([(tip_x, tip_y), base_left, base_notch, base_right], fill=(37, 99, 235, 250))

    canvas.alpha_composite(arrow_layer)


def render_dmg_background() -> Image.Image:
    """Renders the full 4x supersampled Fabushi DMG background artwork."""
    w = CANVAS_W * SUPERSAMPLE
    h = CANVAS_H * SUPERSAMPLE
    canvas = make_pastel_background(w, h)

    # Perimeter Fabushi companions — carefully arranged around the borders so the
    # entire center drop zone (x=90..510, y=108..300) remains 100% open & serene!

    # Top-left peeking glossy sky-blue jellyfish companion
    draw_organic_blob(
        canvas,
        cx=32,
        cy=92,
        rx=46,
        ry=38,
        angle_deg=18,
        base_color=(125, 211, 252),       # sky-300
        highlight_color=(224, 242, 254),
        shadow_color=(56, 189, 248),
        scale=SUPERSAMPLE,
        wobble=0.05,
        phase=0.4,
        jelly_legs=True,
        eye_dx=8,
        eye_dy=2,
        smile=True,
        sparks=[(86, 86, 94, 82), (88, 95, 97, 94)],
        spark_color=(56, 189, 248),
    )

    # Top-left small warm sunshine buddy
    draw_organic_blob(
        canvas,
        cx=128,
        cy=44,
        rx=16,
        ry=12,
        angle_deg=-8,
        base_color=(253, 211, 118),
        highlight_color=(254, 243, 199),
        shadow_color=(245, 158, 11),
        scale=SUPERSAMPLE,
        wobble=0.06,
        phase=1.2,
        eye_dx=1,
        eye_dy=1,
    )

    # Top-center-left periwinkle buddy
    draw_organic_blob(
        canvas,
        cx=216,
        cy=60,
        rx=18,
        ry=14,
        angle_deg=10,
        base_color=(157, 178, 252),
        highlight_color=(224, 231, 255),
        shadow_color=(99, 102, 241),
        scale=SUPERSAMPLE,
        wobble=0.05,
        phase=2.1,
        eye_dx=1,
        eye_dy=1,
    )

    # Top-center-right vibrant mint-aqua buddy
    draw_organic_blob(
        canvas,
        cx=348,
        cy=46,
        rx=29,
        ry=22,
        angle_deg=-5,
        base_color=(74, 222, 182),
        highlight_color=(209, 250, 229),
        shadow_color=(16, 185, 129),
        scale=SUPERSAMPLE,
        wobble=0.06,
        phase=0.9,
        eye_dx=0,
        eye_dy=2,
        smile=True,
        sparks=[(381, 28, 386, 20), (387, 34, 395, 30)],
        spark_color=(16, 185, 129),
    )

    # Top-right big friendly Fabushi periwinkle-sky jellyfish
    draw_organic_blob(
        canvas,
        cx=528,
        cy=56,
        rx=48,
        ry=40,
        angle_deg=-20,
        base_color=(147, 197, 253),       # blue-300
        highlight_color=(239, 246, 255),
        shadow_color=(59, 130, 246),
        scale=SUPERSAMPLE,
        wobble=0.05,
        phase=1.7,
        jelly_legs=True,
        eye_dx=-6,
        eye_dy=2,
        smile=True,
        sparks=[(576, 30, 584, 23), (582, 39, 591, 36)],
        spark_color=(96, 165, 250),
    )

    # Upper-right tiny lavender-blue buddy
    draw_organic_blob(
        canvas,
        cx=444,
        cy=96,
        rx=14,
        ry=11,
        angle_deg=-12,
        base_color=(165, 180, 252),
        highlight_color=(238, 242, 255),
        shadow_color=(129, 140, 248),
        scale=SUPERSAMPLE,
        wobble=0.05,
        phase=0.3,
        eye_dx=-1,
        eye_dy=1,
    )

    # Far-left mid soft lavender-sky buddy
    draw_organic_blob(
        canvas,
        cx=38,
        cy=232,
        rx=24,
        ry=28,
        angle_deg=-14,
        base_color=(168, 212, 255),
        highlight_color=(236, 248, 255),
        shadow_color=(96, 165, 250),
        scale=SUPERSAMPLE,
        wobble=0.06,
        phase=2.6,
        eye_dx=4,
        eye_dy=-1,
        sparks=[(10, 260, 17, 264), (16, 267, 22, 273)],
        spark_color=(96, 165, 250),
    )

    # Far-right peeking warm coral buddy
    draw_organic_blob(
        canvas,
        cx=578,
        cy=194,
        rx=28,
        ry=22,
        angle_deg=8,
        base_color=(253, 152, 138),
        highlight_color=(255, 228, 224),
        shadow_color=(244, 102, 86),
        scale=SUPERSAMPLE,
        wobble=0.05,
        phase=1.1,
        eye_dx=-5,
        eye_dy=1,
        sparks=[(542, 185, 533, 182), (541, 195, 532, 197)],
        spark_color=(244, 114, 100),
    )

    # Lower-right tiny peach-pink buddy
    draw_organic_blob(
        canvas,
        cx=518,
        cy=268,
        rx=15,
        ry=11,
        angle_deg=-12,
        base_color=(254, 186, 164),
        highlight_color=(255, 237, 230),
        shadow_color=(251, 146, 120),
        scale=SUPERSAMPLE,
        wobble=0.06,
        phase=0.7,
        eye_dx=-1,
        eye_dy=1,
    )

    # Bottom-left big sunny golden-apricot buddy
    draw_organic_blob(
        canvas,
        cx=104,
        cy=356,
        rx=46,
        ry=35,
        angle_deg=-6,
        base_color=(253, 204, 102),
        highlight_color=(254, 243, 199),
        shadow_color=(245, 158, 11),
        scale=SUPERSAMPLE,
        wobble=0.06,
        phase=0.5,
        eye_dx=3,
        eye_dy=-4,
        smile=True,
    )

    # Bottom-center turquoise-cyan Fabushi companion
    draw_organic_blob(
        canvas,
        cx=300,
        cy=364,
        rx=34,
        ry=25,
        angle_deg=2,
        base_color=(56, 206, 222),
        highlight_color=(207, 250, 254),
        shadow_color=(14, 165, 233),
        scale=SUPERSAMPLE,
        wobble=0.06,
        phase=1.8,
        eye_dx=0,
        eye_dy=-2,
        smile=True,
        sparks=[(328, 332, 333, 324), (336, 338, 344, 334)],
        spark_color=(14, 165, 233),
    )

    # Bottom-right vibrant ocean-indigo jellyfish buddy
    draw_organic_blob(
        canvas,
        cx=506,
        cy=348,
        rx=36,
        ry=28,
        angle_deg=-26,
        base_color=(99, 134, 248),
        highlight_color=(199, 210, 254),
        shadow_color=(67, 88, 228),
        scale=SUPERSAMPLE,
        wobble=0.06,
        phase=2.4,
        eye_dx=-2,
        eye_dy=-2,
        smile=True,
    )

    # Subtle translucent ocean bubbles completing the Fabushi aquatic mood
    for bx, by, br in (
        (90, 128, 6.5),
        (264, 92, 5.5),
        (398, 76, 6.0),
        (78, 294, 5.5),
        (222, 346, 6.0),
        (388, 348, 5.5),
        (466, 296, 4.8),
        (556, 240, 5.0),
    ):
        draw_bubble(canvas, bx, by, br, SUPERSAMPLE)

    # Iconic arched drag-to-Applications arrow right between Fabushi and Applications
    draw_curved_drag_arrow(canvas, SUPERSAMPLE)

    return canvas.convert("RGB")


def render_finder_preview(
    bg_2x: Image.Image,
    app_icon_path: Path,
    preview_out: Path,
    version: str = "2.57.2",
) -> None:
    """Renders a realistic macOS Finder popup window preview at 2x for visual verification."""
    title_h = 56  # 28pt @2x
    view_h = 840  # 420pt @2x
    w = 1200
    preview = Image.new("RGBA", (w, title_h + view_h), (42, 42, 46, 255))
    draw = ImageDraw.Draw(preview)

    # Dark macOS Finder titlebar
    draw.rectangle([0, 0, w, title_h], fill=(44, 45, 50, 255))
    # Traffic lights
    for idx, col in enumerate(((255, 95, 86), (255, 189, 46), (39, 201, 63))):
        tx = 32 + idx * 40
        ty = title_h // 2
        draw.ellipse([tx - 12, ty - 12, tx + 12, ty + 12], fill=(*col, 255))

    # Paste top 840px of 2x background
    preview.paste(bg_2x.crop((0, 0, w, view_h)).convert("RGBA"), (0, title_h))

    # Left icon: real Fabushi AppIcon-512.png centered at (168*2, 196*2) with 118*2 size
    icon_sz = 118 * 2
    if app_icon_path.is_file():
        app_ic = Image.open(app_icon_path).convert("RGBA").resize((icon_sz, icon_sz), Image.Resampling.LANCZOS)
        # Small titlebar volume icon
        mini_ic = app_ic.resize((30, 30), Image.Resampling.LANCZOS)
        preview.alpha_composite(mini_ic, (w // 2 - 115, (title_h - 30) // 2))
        preview.alpha_composite(app_ic, (168 * 2 - icon_sz // 2, title_h + 196 * 2 - icon_sz // 2))

    # Right icon: simulated macOS blue Applications folder centered at (432*2, 196*2)
    fx, fy = 432 * 2, title_h + 196 * 2
    fw, fh = 204, 166
    folder_layer = Image.new("RGBA", preview.size, (0, 0, 0, 0))
    fdraw = ImageDraw.Draw(folder_layer)
    # Folder back tab
    fdraw.rounded_rectangle(
        [fx - fw // 2, fy - fh // 2, fx - fw // 2 + 86, fy - fh // 2 + 46],
        radius=16,
        fill=(64, 166, 232, 255),
    )
    # Folder front body
    fdraw.rounded_rectangle(
        [fx - fw // 2, fy - fh // 2 + 20, fx + fw // 2, fy + fh // 2],
        radius=22,
        fill=(96, 192, 248, 255),
        outline=(54, 148, 218, 255),
        width=3,
    )
    # Stylized 'A' glyph in center
    fdraw.line([(fx, fy - 24), (fx - 34, fy + 46)], fill=(38, 128, 198, 230), width=11)
    fdraw.line([(fx, fy - 24), (fx + 34, fy + 46)], fill=(38, 128, 198, 230), width=11)
    fdraw.line([(fx - 32, fy + 24), (fx + 32, fy + 24)], fill=(38, 128, 198, 230), width=10)
    preview.alpha_composite(folder_layer)

    # Labels
    draw = ImageDraw.Draw(preview)
    draw.text((w // 2 - 74, 18), f"Fabushi {version}", fill=(235, 235, 240, 255))
    draw.text((168 * 2 - 36, title_h + 196 * 2 + icon_sz // 2 + 16), "Fabushi", fill=(32, 36, 44, 255))
    draw.text((432 * 2 - 58, title_h + 196 * 2 + icon_sz // 2 + 16), "Applications", fill=(32, 36, 44, 255))

    preview_out.parent.mkdir(parents=True, exist_ok=True)
    preview.convert("RGB").save(preview_out, "PNG")


def main() -> int:
    parser = argparse.ArgumentParser(description="Generate Fabushi macOS DMG background PNGs (1x & 2x).")
    parser.add_argument(
        "--out-dir",
        type=Path,
        default=Path(__file__).resolve().parent,
        help="Directory for dmg_background.png and dmg_background@2x.png",
    )
    parser.add_argument(
        "--preview",
        type=Path,
        default=None,
        help="Optional output path for simulated macOS Finder popup preview PNG",
    )
    args = parser.parse_args()

    out_dir = args.out_dir.resolve()
    out_dir.mkdir(parents=True, exist_ok=True)

    hi_res = render_dmg_background()
    img_2x = hi_res.resize((CANVAS_W * 2, CANVAS_H * 2), Image.Resampling.LANCZOS)
    img_1x = hi_res.resize((CANVAS_W, CANVAS_H), Image.Resampling.LANCZOS)

    out_1x = out_dir / "dmg_background.png"
    out_2x = out_dir / "dmg_background@2x.png"
    img_1x.save(out_1x, "PNG", dpi=(72, 72), optimize=True)
    img_2x.save(out_2x, "PNG", dpi=(144, 144), optimize=True)
    print(f"Generated {out_1x} ({img_1x.size[0]}x{img_1x.size[1]}, {out_1x.stat().st_size} bytes)")
    print(f"Generated {out_2x} ({img_2x.size[0]}x{img_2x.size[1]}, {out_2x.stat().st_size} bytes)")

    if args.preview:
        repo_root = Path(__file__).resolve().parents[2]
        app_icon = repo_root / "crates" / "gpui_telegram_desktop" / "assets" / "AppIcon-512.png"
        render_finder_preview(img_2x, app_icon, args.preview)
        print(f"Generated Finder preview at {args.preview}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
