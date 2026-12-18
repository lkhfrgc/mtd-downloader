"""Generate the MTD application icon set without external artwork."""
from pathlib import Path

from PIL import Image, ImageDraw


ROOT = Path(__file__).resolve().parents[1]
OUT = ROOT / "src-tauri" / "icons"


def make_icon(size: int = 1024) -> Image.Image:
    scale = size / 1024
    image = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    gradient = Image.new("RGBA", (size, size))
    pixels = gradient.load()
    for y in range(size):
        for x in range(size):
            t = (x + y) / (2 * size)
            r = int(12 + 17 * t)
            g = int(120 + 66 * t)
            b = int(94 + 50 * t)
            pixels[x, y] = (r, g, b, 255)
    mask = Image.new("L", (size, size), 0)
    ImageDraw.Draw(mask).rounded_rectangle(
        (28 * scale, 28 * scale, 996 * scale, 996 * scale),
        radius=230 * scale,
        fill=255,
    )
    image.paste(gradient, (0, 0), mask)
    draw = ImageDraw.Draw(image)

    # Three motion strokes: parallel threads converging into one download.
    for i, alpha in enumerate((80, 130, 180)):
        left = (158 + i * 88) * scale
        right = (690 - i * 70) * scale
        draw.rounded_rectangle(
            (left, (250 + i * 70) * scale, right, (284 + i * 70) * scale),
            radius=18 * scale,
            fill=(255, 255, 255, alpha),
        )

    # Download shaft and arrow head.
    draw.rounded_rectangle(
        (446 * scale, 350 * scale, 578 * scale, 635 * scale),
        radius=42 * scale,
        fill=(255, 255, 255, 255),
    )
    draw.polygon(
        [
            (324 * scale, 560 * scale),
            (512 * scale, 754 * scale),
            (700 * scale, 560 * scale),
        ],
        fill=(255, 255, 255, 255),
    )
    # Landing tray.
    draw.rounded_rectangle(
        (216 * scale, 796 * scale, 808 * scale, 848 * scale),
        radius=26 * scale,
        fill=(255, 255, 255, 235),
    )
    return image


def main() -> None:
    OUT.mkdir(parents=True, exist_ok=True)
    master = make_icon()
    for size in (32, 128, 256, 512):
        master.resize((size, size), Image.Resampling.LANCZOS).save(
            OUT / f"{size}x{size}.png"
        )
    master.resize((256, 256), Image.Resampling.LANCZOS).save(
        OUT / "icon.ico",
        sizes=[(16, 16), (24, 24), (32, 32), (48, 48), (64, 64), (128, 128), (256, 256)],
    )
    print(f"icons written to {OUT}")


if __name__ == "__main__":
    main()
