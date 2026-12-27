"""Draws the logo: python assets/logo.py (needs Pillow and Segoe UI)."""
from pathlib import Path
from PIL import Image, ImageDraw, ImageFont

HERE = Path(__file__).parent
S = 2048  # drawn large, then scaled down for smooth edges


def lerp(a, b, t):
    return tuple(round(x + (y - x) * t) for x, y in zip(a, b))


def mark():
    """A signal trace in the shape of an M, over a fading waterfall."""
    img = Image.new("RGBA", (S, S))
    d = ImageDraw.Draw(img)
    d.rounded_rectangle((0, 0, S - 1, S - 1), radius=S // 5, fill=(11, 24, 48, 255))
    # Waterfall: rows of marks that dim as they age.
    for row, alpha in enumerate((200, 130, 70)):
        y = 1500 + row * 130
        for x, w in ((330, 150), (610, 90), (830, 210), (1180, 120), (1420, 260)):
            d.rounded_rectangle((x, y, x + w, y + 70), radius=35, fill=(60, 140, 220, alpha))
    pts = [(330, 1270), (650, 450), (1024, 1040), (1398, 450), (1718, 1270)]
    cyan, green = (70, 210, 255), (90, 235, 140)
    steps = 400
    for i, (a, b) in enumerate(zip(pts, pts[1:])):
        for k in range(steps + 1):
            t = k / steps
            x, y = a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t
            c = lerp(cyan, green, (x - 330) / 1388)
            d.ellipse((x - 95, y - 95, x + 95, y + 95), fill=c + (255,))
    return img


logo = mark()
logo.resize((512, 512), Image.LANCZOS).save(HERE / "logo.png")
logo.resize((256, 256), Image.LANCZOS).save(HERE / "logo.ico", sizes=[(n, n) for n in (16, 32, 48, 64, 128, 256)])

banner = Image.new("RGBA", (1600, 400), (11, 24, 48, 255))
banner.alpha_composite(logo.resize((320, 320), Image.LANCZOS), (50, 40))
d = ImageDraw.Draw(banner)
bold = ImageFont.truetype("C:/Windows/Fonts/segoeuib.ttf", 140)
small = ImageFont.truetype("C:/Windows/Fonts/segoeui.ttf", 50)
d.text((420, 75), "ModeMaster", font=bold, fill=(235, 242, 250))
d.text((420 + d.textlength("ModeMaster ", font=bold), 75), "RS", font=bold, fill=(90, 235, 140))
d.text((428, 265), "FT8 and FT4 for FlexRadio", font=small, fill=(150, 190, 235))
banner.save(HERE / "banner.png")
