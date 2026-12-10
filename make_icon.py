"""Draw the app icon: a crop frame around a four-point star, on a dark rounded tile.
Usage: python make_icon.py <out.ico> <preview.png>"""
import math, sys
from PIL import Image, ImageDraw, ImageFilter

S = 1024  # draw big, shrink for smooth edges

def tile():
    img = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    # vertical gradient, deep indigo to near-black blue
    grad = Image.new("RGBA", (S, S))
    gd = ImageDraw.Draw(grad)
    top, bottom = (58, 46, 120), (14, 20, 48)
    for y in range(S):
        t = y / (S - 1)
        gd.line([(0, y), (S, y)], fill=tuple(round(a + (b - a) * t) for a, b in zip(top, bottom)) + (255,))
    mask = Image.new("L", (S, S), 0)
    ImageDraw.Draw(mask).rounded_rectangle([24, 24, S - 24, S - 24], radius=200, fill=255)
    img.paste(grad, (0, 0), mask)
    return img

def star(draw, cx, cy, r_long, r_short, fill, points=4, turn=0.0):
    pts = []
    for i in range(points * 2):
        a = math.pi * i / points + turn - math.pi / 2
        r = r_long if i % 2 == 0 else r_short
        pts.append((cx + r * math.cos(a), cy + r * math.sin(a)))
    draw.polygon(pts, fill=fill)

img = tile()

# soft glow behind the star
glow = Image.new("RGBA", (S, S), (0, 0, 0, 0))
gd = ImageDraw.Draw(glow)
gd.ellipse([S/2 - 230, S/2 - 230, S/2 + 230, S/2 + 230], fill=(255, 196, 90, 120))
glow = glow.filter(ImageFilter.GaussianBlur(90))
img = Image.alpha_composite(img, glow)

d = ImageDraw.Draw(img)
c = S / 2
star(d, c, c, 300, 62, (255, 214, 120, 255))                 # main star
star(d, c, c, 150, 40, (255, 248, 225, 255), turn=math.pi / 4)  # bright diagonal core
d.ellipse([c - 52, c - 52, c + 52, c + 52], fill=(255, 255, 255, 255))
for x, y, r in ((265, 300, 26), (760, 735, 22), (745, 285, 14), (290, 745, 12)):
    star(d, x, y, r * 2.2, r * 0.5, (190, 205, 255, 255))      # small background stars

# crop corner marks
w, inset, arm = 58, 150, 210
for sx, sy in ((1, 1), (-1, 1), (1, -1), (-1, -1)):
    x0 = inset if sx == 1 else S - inset
    y0 = inset if sy == 1 else S - inset
    xs = sorted([x0, x0 + sx * arm]); ys = sorted([y0, y0 + sy * w])
    d.rectangle([xs[0], ys[0], xs[1], ys[1]], fill=(255, 255, 255, 255))
    xs = sorted([x0, x0 + sx * w]); ys = sorted([y0, y0 + sy * arm])
    d.rectangle([xs[0], ys[0], xs[1], ys[1]], fill=(255, 255, 255, 255))

out_ico, out_png = sys.argv[1], sys.argv[2]
big = img.resize((256, 256), Image.LANCZOS)
big.save(out_png)
big.save(out_ico, sizes=[(16, 16), (20, 20), (24, 24), (32, 32), (40, 40), (48, 48), (64, 64), (96, 96), (128, 128), (256, 256)])
# preview of the small sizes side by side
row = Image.new("RGBA", (16 + 24 + 32 + 48 + 64 + 6 * 8, 64), (40, 40, 44, 255))
x = 8
for n in (16, 24, 32, 48, 64):
    row.paste(img.resize((n, n), Image.LANCZOS), (x, 64 - n), img.resize((n, n), Image.LANCZOS)); x += n + 8
row.resize((row.width * 3, row.height * 3), Image.NEAREST).save(out_png.replace(".png", "_small.png"))
print("ok")
