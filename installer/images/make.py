"""Draws the installer's wizard images from the app icon (apps/desktop/app-icon.svg).

Run after changing the logo: python installer/images/make.py (needs Pillow and the app's
node_modules for Inter). The PNGs are committed, so building the installer needs neither.
"""

from pathlib import Path

from PIL import Image, ImageDraw, ImageFilter, ImageFont

HERE = Path(__file__).parent
FONT = HERE.parents[1] / "apps/desktop/node_modules/@fontsource/inter/files/inter-latin-{}-normal.woff2"
GROUND, SIDEBAR, BORDER = "#0E0F12", "#121418", "#262A31"
TEXT, MUTED = "#E8EAED", "#A3AAB5"
GREEN, BLUE, ORANGE, EDGE = "#45D6A0", "#7AB0FF", "#F0A35E", "#3A3F48"
SS = 4  # supersampling: draw large, then downscale for smooth edges


def icon(d: ImageDraw.ImageDraw, x: float, y: float, size: float) -> None:
    """The 28-unit app icon with its top-left corner at (x, y)."""
    k = size / 28
    p = lambda u, v: (x + u * k, y + v * k)  # noqa: E731
    # SVG strokes straddle the path; Pillow outlines grow inward, so widen the box by half a stroke.
    d.rounded_rectangle([p(0.25, 0.25), p(27.75, 27.75)], radius=8.75 * k, fill=GROUND, outline=GREEN, width=round(1.5 * k))
    a, b, c = p(10, 11), p(18, 11), p(14, 18.5)
    for s, e in ((a, b), (a, c), (b, c)):
        d.line([s, e], fill=EDGE, width=round(1.2 * k))
    for (cx, cy), color in ((a, GREEN), (b, BLUE), (c, ORANGE)):
        r = 2.4 * k
        d.ellipse([cx - r, cy - r, cx + r, cy + r], fill=color)


def small(px: int) -> Image.Image:
    img = Image.new("RGBA", (px * SS, px * SS), (0, 0, 0, 0))
    icon(ImageDraw.Draw(img), 0, 0, px * SS)
    return img.resize((px, px), Image.LANCZOS)


def large(w: int, h: int) -> Image.Image:
    s = w / 202 * SS  # one base pixel (100% DPI) in supersampled pixels
    W, H = w * SS, h * SS
    img = Image.new("RGB", (W, H), GROUND)
    d = ImageDraw.Draw(img)
    for yy in range(H):  # sidebar tone at the top fading into the ground
        t = yy / H
        g = tuple(round(int(SIDEBAR[i : i + 2], 16) * (1 - t) + int(GROUND[i : i + 2], 16) * t) for i in (1, 3, 5))
        d.line([(0, yy), (W, yy)], fill=g)

    # Faint constellation, the logo's motif, behind everything.
    net = Image.new("RGBA", (W, H), (0, 0, 0, 0))
    n = ImageDraw.Draw(net)
    nodes = [(22, 40), (70, 18), (150, 34), (186, 92), (30, 300), (96, 338), (168, 288), (182, 362), (14, 214), (190, 206)]
    for i, j in ((0, 1), (1, 2), (2, 3), (4, 5), (5, 6), (6, 7), (4, 8), (3, 9), (6, 9)):
        n.line([(nodes[i][0] * s, nodes[i][1] * s), (nodes[j][0] * s, nodes[j][1] * s)], fill=BORDER, width=round(1 * s))
    for (cx, cy), color in zip(nodes, [GREEN, BLUE, ORANGE, BLUE, ORANGE, GREEN, BLUE, GREEN, BLUE, ORANGE]):
        r = 2.2 * s
        n.ellipse([cx * s - r, cy * s - r, cx * s + r, cy * s + r], fill=color + "55")
    img.paste(net, (0, 0), net)

    # Soft glow behind the icon.
    glow = Image.new("RGBA", (W, H), (0, 0, 0, 0))
    gd = ImageDraw.Draw(glow)
    cx, cy, r = 101 * s, 150 * s, 70 * s
    gd.ellipse([cx - r, cy - r, cx + r, cy + r], fill=GREEN + "26")
    glow = glow.filter(ImageFilter.GaussianBlur(28 * s))
    img.paste(glow, (0, 0), glow)

    size = 84 * s
    icon(d, cx - size / 2, cy - size / 2, size)
    for text, weight, px, y, color in (("AgentSuite", 600, 24, 214, TEXT), ("The shared brain for your AIs", 400, 11.5, 246, MUTED)):
        font = ImageFont.truetype(str(FONT).format(weight), round(px * s))
        d.text((W / 2, y * s), text, font=font, fill=color, anchor="ma")
    return img.resize((w, h), Image.LANCZOS)


if __name__ == "__main__":
    # Image areas at 100%, 150%, 200% and 250% DPI (Inno Setup picks the closest).
    for w, h in ((202, 386), (336, 643), (430, 824), (534, 1022)):
        large(w, h).save(HERE / f"wizard-{w}.png", optimize=True)
    for px in (58, 97, 124, 159):
        small(px).save(HERE / f"wizard-small-{px}.png", optimize=True)
