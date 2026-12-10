"""Draws the throng mark: a phyllotaxis swarm around an engine core, on warm ink."""
import math
from PIL import Image, ImageDraw, ImageFilter

S = 1024
img = Image.new("RGBA", (S, S), (0, 0, 0, 0))
bg = Image.new("RGBA", (S, S), (0, 0, 0, 0))
d = ImageDraw.Draw(bg)
d.rounded_rectangle([40, 40, S - 40, S - 40], radius=220, fill=(14, 15, 18, 255))
img = Image.alpha_composite(img, bg)

glow = Image.new("RGBA", (S, S), (0, 0, 0, 0))
g = ImageDraw.Draw(glow)
cx = cy = S / 2
golden = math.pi * (3 - math.sqrt(5))
n = 150
for i in range(n):
    r = 30 * math.sqrt(i + 4)
    if r > 400:
        break
    a = i * golden
    x, y = cx + r * math.cos(a), cy + r * math.sin(a)
    rad = 7 + 9 * (1 - r / 420)
    col = (236, 232, 220, 235)
    if i in (23, 57, 91):
        col = (95, 227, 176, 255)
        rad += 5
    g.ellipse([x - rad, y - rad, x + rad, y + rad], fill=col)
# engine core ring
g.ellipse([cx - 58, cy - 58, cx + 58, cy + 58], outline=(242, 193, 78, 255), width=14)
blur = glow.filter(ImageFilter.GaussianBlur(10))
img = Image.alpha_composite(img, blur)
img = Image.alpha_composite(img, glow)
img.save("crates/app/icons/icon.png")
img.resize((512, 512), Image.LANCZOS).save("ui/public/icon.png")
for sz in (32, 128):
    img.resize((sz, sz), Image.LANCZOS).save(f"crates/app/icons/{sz}x{sz}.png")
img.resize((256, 256), Image.LANCZOS).save("crates/app/icons/128x128@2x.png")
img.save("crates/app/icons/icon.ico", sizes=[(16, 16), (24, 24), (32, 32), (48, 48), (64, 64), (128, 128), (256, 256)])
print("ok")
