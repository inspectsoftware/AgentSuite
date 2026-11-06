"""Draws the installer's wizard images from the app icon (apps/desktop/app-icon.svg).

Run after changing the logo: python installer/images/make.py (needs Pillow and the app's
node_modules for Inter and JetBrains Mono). The PNGs are committed, so building the installer
needs neither.
"""

from pathlib import Path

from PIL import Image, ImageDraw, ImageFont

HERE = Path(__file__).parent
FONTS = HERE.parents[1] / "apps/desktop/node_modules/@fontsource"
INTER = str(FONTS / "inter/files/inter-latin-{}-normal.woff2")
MONO = str(FONTS / "jetbrains-mono/files/jetbrains-mono-latin-500-normal.woff2")
# The app's tokens (apps/desktop/src/app.css).
GROUND, GRID, LINE = "#111111", "#191919", "#2F2F2F"
TEXT, MUTED, FAINT = "#EDEDED", "#B4B4B4", "#8F8F8F"
ACCENT, ACCENT2 = "#4FE08F", "#1FB871"
SS = 4  # supersampling: draw large, then downscale for smooth edges


def icon(d: ImageDraw.ImageDraw, x: float, y: float, size: float) -> None:
    """The 28-unit app icon with its top-left corner at (x, y): a peak's contour rings and its stem."""
    k = size / 28
    p = lambda u, v: (x + u * k, y + v * k)  # noqa: E731
    w = max(1, round(1.3 * k))
    # SVG strokes straddle the path; Pillow outlines grow inward, so widen the box by half a stroke.
    d.rectangle([p(0, 0), p(28, 28)], fill=GROUND)
    d.rectangle([p(0.25, 0.25), p(27.75, 27.75)], outline=LINE, width=round(1.5 * k))
    for cx, cy, rx, ry, color in ((14, 20, 9.5, 3.4, ACCENT2), (14, 16.6, 6.4, 2.4, ACCENT), (14, 13.4, 3.2, 1.3, ACCENT)):
        d.ellipse([p(cx - rx - 0.65, cy - ry - 0.65), p(cx + rx + 0.65, cy + ry + 0.65)], outline=color, width=w)
    d.line([p(14, 13.4), p(14, 7.2)], fill=ACCENT, width=w)
    d.rectangle([p(12.4, 4), p(15.6, 7.2)], fill=ACCENT)


def small(px: int) -> Image.Image:
    img = Image.new("RGBA", (px * SS, px * SS), (0, 0, 0, 0))
    icon(ImageDraw.Draw(img), 0, 0, px * SS)
    return img.resize((px, px), Image.LANCZOS)


def large(w: int, h: int) -> Image.Image:
    s = w / 202 * SS  # one base pixel (100% DPI) in supersampled pixels
    W, H = w * SS, h * SS
    img = Image.new("RGB", (W, H), GROUND)
    d = ImageDraw.Draw(img)
    # The blueprint grid the app's views stand on.
    step = 24 * s
    for i in range(int(W / step) + 1):
        d.line([(i * step, 0), (i * step, H)], fill=GRID, width=max(1, round(s)))
    for j in range(int(H / step) + 1):
        d.line([(0, j * step), (W, j * step)], fill=GRID, width=max(1, round(s)))

    # The Border's contour rings around the icon, faint, as if the mark stood on its peak.
    cx, cy = 101 * s, 150 * s
    for r, color in ((150, "#1A1A1A"), (124, "#1D1D1D"), (100, "#202020"), (78, "#24302A"), (58, "#2B3A30")):
        d.ellipse([cx - r * s, cy + 46 * s - r * 0.36 * s, cx + r * s, cy + 46 * s + r * 0.36 * s], outline=color, width=max(1, round(s)))

    size = 84 * s
    icon(d, cx - size / 2, cy - size / 2, size)
    for text, weight, px, y, color in (("Atoma", 500, 24, 214, TEXT), ("The shared brain for your AIs", 400, 11.5, 246, MUTED)):
        font = ImageFont.truetype(INTER.format(weight), round(px * s))
        d.text((W / 2, y * s), text, font=font, fill=color, anchor="ma")
    mono = ImageFont.truetype(MONO, round(9 * s))
    d.text((W / 2, (386 - 22) * s), "LOCAL  ·  MCP  ·  ONE BRAIN", font=mono, fill=FAINT, anchor="ma")
    return img.resize((w, h), Image.LANCZOS)


if __name__ == "__main__":
    # Image areas at 100%, 150%, 200% and 250% DPI (Inno Setup picks the closest).
    for w, h in ((202, 386), (336, 643), (430, 824), (534, 1022)):
        large(w, h).save(HERE / f"wizard-{w}.png", optimize=True)
    for px in (58, 97, 124, 159):
        small(px).save(HERE / f"wizard-small-{px}.png", optimize=True)
