"""Writes `preview.txt`, which the tests of `preview.rs` compare with: the piece of
an export that 1.1.0 previews, and what it says of a finished preview.

    .venv\\Scripts\\python.exe native\\dfv_app\\src\\viewer\\tools\\tables\\make_preview.py

Nothing appears on the screen, and no window is made: only two of its functions are
called. The same table comes out each time.

The lines, in columns parted by tabs:

    region  CX CY W H ANGLE  WIDTH HEIGHT  X Y   PX PY PW PH TW TH WHOLE
            the box in the picture and its angle, the export's size, the middle of
            the view; and what `preview_region` makes of it
    words   KEY QUALITY LOSSLESS  WIDTH HEIGHT TW TH WHOLE  BYTES SECONDS  N OFF
            WHAT TEXT
            `describe_preview`, where of 300 values the first N are OFF higher in
            the file
"""
import math
import os
import random
import shutil
import sys
import tempfile
import types

# Before anything of the program: no screen, and no folder of the user's.
SCRATCH = tempfile.mkdtemp(prefix="dfv-tables-")
os.environ["QT_QPA_PLATFORM"] = "offscreen"
os.environ["LOCALAPPDATA"] = tempfile.tempdir = SCRATCH

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, *[os.pardir] * 6))
sys.path.insert(0, ROOT)

import numpy as np                  # noqa: E402

import deep_field_viewer as dfv     # noqa: E402
import imaging as im                # noqa: E402

dfv.im = im     # (It is loaded late there.)


def num(x):
    return repr(int(x)) if x == int(x) else repr(x)


def regions(dice):
    for n in range(2000):
        # The picture, and a box that lies in it, turned or not.
        width, height = dice.choice([(300, 200), (6000, 4000), (10800, 7200), (40000, 30000), (250, 90000)])
        angle = dice.choice([0.0, 0.0, 3.4, -12.25, 90.0, 180.0, round(dice.uniform(-180, 180), 2)])
        w, h = (round(side * dice.uniform(0.02, 1), dice.choice([0, 1, 3])) for side in (width, height))
        cx, cy = (round(side * dice.uniform(0.2, 0.8), 2) for side in (width, height))
        if n % 5 == 0:
            cx, cy, w, h, angle = width / 2, height / 2, width, height, 0.0
        # What is made of it: its own pixels, or more, or fewer.
        by = dice.choice([1, 1, dice.uniform(0.1, 9)])
        out_w, out_h = max(1, round(w * by)), max(1, round(h * by))
        if n % 7 == 0:
            out_w, out_h = dice.choice([(4000, 4000), (4000, 4001), (16000001, 1), (3999, 40000), (90000, 200)])
        # The middle of the view: in the picture, and a little outside too.
        at = tuple(round(side * dice.uniform(-0.1, 1.1), 2) for side in (width, height))
        box, size, whole = dfv.preview_region((cx, cy, w, h), angle, out_w, out_h, at)
        yield "\t".join(["region", " ".join(map(num, (cx, cy, w, h, angle, out_w, out_h, *at))),
                         " ".join(map(num, (*box, *size, whole)))])


def words(dice):
    keys = [k for k in im.formats.SAVE if k != "ico"]
    for n in range(120):
        spec = im.formats.SAVE[keys[n % len(keys)]]
        lossless, quality = spec.lossless and dice.random() < 0.4, dice.randint(1, 100)
        out = dice.randint(1, 60000), dice.randint(1, 60000)
        whole = out[0] * out[1] <= dfv.PREVIEW_MAX_PIXELS
        size = out if whole else (min(4000, out[0]), min(4000, out[1]))
        bytes_, seconds = dice.randint(0, 1 << dice.randint(10, 34)), round(math.exp(dice.uniform(-6, 5)), 4)
        count = dice.choice([0, 1, 3, 299, 300, dice.randint(0, 300)])
        off = dice.choice([1, 2, 255, dice.randint(1, 255)])
        before, after = np.zeros((10, 10, 3), np.uint8), np.zeros(300, np.uint8)
        after[:count] = off
        views = [(types.SimpleNamespace(full=full, icc=None), None) for full in (before, after.reshape(before.shape))]
        said = dfv.describe_preview(
            dict(spec=spec, lossless=lossless, quality=quality, size=size, out=out, whole=whole),
            dict(bytes=bytes_, colour="-"), seconds, views)
        numbers = (quality, lossless, *out, *size, whole, bytes_, seconds, count, off)
        yield "\t".join(["words", spec.key, " ".join(map(num, numbers)), said["what"], said["text"]])


def main():
    dice = random.Random(10)
    with open(os.path.join(HERE, "preview.txt"), "w", encoding="utf-8", newline="\n") as out:
        for line in [*regions(dice), *words(dice)]:
            out.write(line + "\n")


main()
shutil.rmtree(SCRATCH, ignore_errors=True)
