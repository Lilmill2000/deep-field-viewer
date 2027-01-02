"""How near a JPEG that is read at less than its size comes to the same one read whole, in
`dfv-server` and in the real Imaginary: G8 of ENGINE_DESIGN 2, and what it costs.

    python3 native/ci/server_reduced.py PROGRAM PHOTO.jpg... [--old PROGRAM] [--time]

Each program is held against itself: what it makes of the JPEG, and what it makes of it when it
has to read all of it (ours with a crop of the whole picture, Imaginary from the same pixels as a
PNG). So a difference between their filters doesn't count, but a shift by part of a pixel does.
The last two columns hold what each makes of the JPEG against Pillow's Lanczos of all of it: there
the filters count, too. All of it as PNGs, with no loss of their own.
Besides the photos there are text and drawings with hard edges, made here.

Sizes: 128 to 1024, and those just below each limit at which ours reads less, the worst for it.
--old: another build of ours, at its own worst sizes (1.5 times). --time: how long each takes
instead, to JPEG, one request and four at a time. Needs Docker, Pillow and numpy.
"""
import argparse
import collections
import concurrent.futures
import io
import json
import statistics
import time
from pathlib import Path

from PIL import Image, ImageDraw, ImageFont

from serving import Imaginary, Server, decibels, saved

SYSTEM = "debian:13-slim"
SPARE, OLD = 2.52, 1.5
FONT = "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf"


def text(width=4960, height=3508):
    """A page as it is scanned or saved: black letters of 20 to 60 pixels on white."""
    page = Image.new("RGB", (width, height), "white")
    draw, y, n = ImageDraw.Draw(page), 100, 0
    while y < height - 120:
        size = 20 + n % 5 * 10
        line = f"{n}: The quick brown fox jumps over the lazy dog, 0123456789; " * 6
        draw.text((100, y), line, "black", ImageFont.truetype(FONT, size))
        y, n = y + size * 3 // 2, n + 1
    return page


def drawing(width=4000, height=3000):
    """A plan: lines of 1 to 7 pixels, circles and areas of plain colours."""
    page = Image.new("RGB", (width, height), "white")
    draw = ImageDraw.Draw(page)
    for n in range(60):
        x, y = n * 397 % width, n * 631 % height
        draw.rectangle((x, y, x + 300 + n * 7, y + 200 + n * 5), ("#d22", "#26b", "#2a4", "#fc3")[n % 4] if n % 3 == 0 else None, "black", 1 + n % 7)
        draw.ellipse((y, x % height, y + 400, x % height + 400), None, ("black", "#26b")[n % 2], 1 + n % 5)
        draw.line((0, n * 50, width, n * 50 + n * 9), "black", 1 + n % 3)
    return page


def fit(side, kind="png", quality=None):
    last = {"width": side, "height": side, "stripmeta": "true", "type": kind, "norotation": "true"}
    return {"operations": json.dumps([{"operation": "fit", "params": last | ({"quality": quality} if quality else {})}])}


def made(answer):
    if answer.status != 200:
        raise SystemExit(answer.words())
    return Image.open(io.BytesIO(answer.body)).convert("RGB")


class Body:
    """A file as if it were an answer."""
    def __init__(self, body):
        self.status, self.body = 200, body


def near(ours, real, old, pictures):
    """The least dB of each at the plain sizes and at the worst, and how many are under 45."""
    table = collections.defaultdict(list)
    for name, body, whole, (w, h) in pictures:
        long = max(w, h)
        worst = lambda spare: [s for n in (1, 2, 4) for s in (int(long * n / 8 / spare) - 1, int(long * n / 8 / spare))]
        for kind, sides in (("plain", [128, 256, 512, 1024]), ("worst", worst(SPARE)), ("old's worst", worst(OLD))):
            for side in sides:
                if side * 1.05 > long:
                    continue
                size = {"width": side, "height": side, "format": "png"}
                ask = lambda s, more={}: made(s.ask("/v1/convert", size | more, body))
                crop = {"crop": f"0,0,{w},{h}"}
                row = {"ours": decibels(ask(ours), ask(ours, crop))}
                if old:
                    row["old"] = decibels(ask(old), ask(old, crop))
                theirs = made(real.ask("/pipeline", fit(side), body))
                row["Imaginary"] = decibels(theirs, made(real.ask("/pipeline", fit(side), whole)))
                # And both beside a third program, which reads all of it.
                good = made(Body(whole)).resize(theirs.size, Image.LANCZOS)
                row["ours, Pillow"], row["Imag., Pillow"] = decibels(ask(ours), good), decibels(theirs, good)
                table[kind].append((name, side, row))
                print(f"  {name:28} {kind:12} {side:5}  " + "  ".join(f"{k} {min(v, 99):5.1f}" for k, v in row.items()), flush=True)
    groups = {"photos": lambda n: not n.startswith("("), "text": lambda n: n == "(text)", "drawing": lambda n: n == "(drawing)"}
    for group, mine in groups.items():
        for kind, rows in table.items():
            rows = [row for name, _, row in rows if mine(name)]
            for who in rows[0] if rows else ():
                all_ = sorted(min(row[who], 99) for row in rows)
                print(f"{group:8} {kind:12} {who:13} least {all_[0]:5.1f}, middle {statistics.median(all_):5.1f} dB, {sum(v < 45 for v in all_)} of {len(all_)} under 45")


def times(servers, pictures, sides):
    """Medians of each in ms, and ours beside Imaginary's."""
    for name, body, _, (w, h) in pictures:
        for side in sides:
            for clients in (1, 4):
                took = {who: [] for who in servers}
                def work(server):
                    one = lambda _: server.ask("/pipeline", fit(side, "jpeg", "80"), body).status
                    with concurrent.futures.ThreadPoolExecutor(clients) as pool:
                        assert set(pool.map(one, range(clients * 2 if clients > 1 else 1))) == {200}
                for run in range(12):
                    for who in list(servers)[:: 1 if run % 2 else -1]:
                        began = time.perf_counter()
                        work(servers[who])
                        if run:
                            took[who].append((time.perf_counter() - began) * 1e3)
                ms = {who: statistics.median(t) for who, t in took.items()}
                told = "  ".join(f"{who} {v:6.1f}" for who, v in ms.items())
                print(f"  {name:28} {w * h / 1e6:4.0f} MP to {side:4}, {clients} at a time: {told}  ours {ms['ours'] / ms['Imaginary']:.2f} x", flush=True)


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("program")
    p.add_argument("photos", nargs="*", type=Path)
    p.add_argument("--old")
    p.add_argument("--time", action="store_true")
    p.add_argument("--cpus", default="2,4")
    p.add_argument("--sides", default="128,256,320,400,512,640,800,1024,1280,1600,2048")
    a = p.parse_intermixed_args()
    bodies = [(f.stem, f.read_bytes()) for f in a.photos]
    if not a.time:
        bodies += [("(text)", saved(text(), quality=90)), ("(drawing)", saved(drawing(), quality=90))]
    pictures = []
    for name, body in bodies:
        picture = Image.open(io.BytesIO(body))
        if picture.getexif().get(274, 1) != 1:
            raise SystemExit(f"{name} is stored turned: Imaginary is asked not to turn it")
        pictures.append((name, body, None if a.time else saved(picture.convert("RGB"), "PNG", compress_level=1, icc_profile=picture.info.get("icc_profile")), picture.size))
    held = ["--cpuset-cpus", a.cpus, "--memory", "2g", "--memory-swap", "2g"] if a.time else []
    with Server(a.program, image=SYSTEM, run=held) as ours, Imaginary(run=held) as real:
        old = Server(a.old, image=SYSTEM, run=held) if a.old else None
        try:
            if a.time:
                times({"ours": ours} | ({"old": old} if old else {}) | {"Imaginary": real}, pictures, [int(s) for s in a.sides.split(",")])
            else:
                near(ours, real, old, pictures)
        finally:
            if old:
                old.stop()


if __name__ == "__main__":
    main()
