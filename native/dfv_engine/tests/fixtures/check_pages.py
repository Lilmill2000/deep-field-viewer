"""The pages of PDFs beside pdfium's drawing of them (P6-F18): the same picture, apart
from the edges of shapes and letters, which every program rounds its own way.

    python native\\dfv_engine\\tests\\fixtures\\check_pages.py [--app dfv_app.exe] [--out DIR] [FILE.pdf...]

(with a Python that has pypdfium2, numpy, scipy and Pillow; without files: those
of make_pdf.py). Each page (the first three) is saved by the program at twice its
size in points and drawn by pdfium at the same size. Printed for each: the mean
difference (of 255); the share of the pixels that differ by more than 32; the most
that a pixel differs that has no edge within two pixels in either picture; and the
most that 32 x 32 pixels differ in their mean (a letter that is missing or
elsewhere is seen there). `--out` keeps both and where they differ.
"""
import argparse
import os
import subprocess
import sys

import numpy as np
import pypdfium2
from PIL import Image
from scipy.ndimage import maximum_filter, minimum_filter

HERE = os.path.dirname(os.path.abspath(__file__))
TARGET = os.path.join(HERE, "..", "..", "..", "target")
# Not drawn here: what asks for a password; and what isn't to be the same: letters without
# their font, which pdfium leaves out.
LEFT_OUT = {"locked.pdf", "asian.pdf"}
# Numbers 300 points high in Helvetica, which isn't in the file: pdfium takes Windows'
# Arial for it, hayro Foxit's letters, and that is seen at such a size. And a field
# that no form of the file names, which pdfium leaves out.
OTHERWISE = {"sizes", "notes"}


def main():
    p = argparse.ArgumentParser()
    p.add_argument("files", nargs="*")
    p.add_argument("--app", default=os.path.join(TARGET, "release", "dfv_app.exe"))
    p.add_argument("--out")
    a = p.parse_args()
    folder = os.path.join(TARGET, "fixtures", "pdf")
    files = a.files or [os.path.join(folder, f) for f in sorted(os.listdir(folder)) if f.endswith(".pdf") and f not in LEFT_OUT]
    out = a.out or os.path.join(TARGET, "tmp")
    os.makedirs(out, exist_ok=True)
    wrong = 0
    for file in files:
        name = os.path.splitext(os.path.basename(file))[0]
        try:
            document = pypdfium2.PdfDocument(file)
            document.init_forms()
        except pypdfium2.PdfiumError as e:
            print(f"{name}: pdfium doesn't open it ({e})")
            continue
        for n in range(min(3, len(document))):
            theirs = document[n].render(scale=2, may_draw_forms=True).to_pil().convert("RGB")
            to = os.path.join(out, f"{name}-{n + 1}-dfv.png")
            r = subprocess.run([a.app, "convert", file, to, "--page", str(n + 1), "--size", f"{theirs.width}x{theirs.height}"],
                               capture_output=True, text=True, timeout=120, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
            if r.returncode:
                print(f"{name} {n + 1}: {r.stderr.strip()}")
                wrong += 1
                continue
            x, y = (np.asarray(im.convert("RGB")).astype(np.int16) for im in (Image.open(to), theirs))
            off = np.abs(x - y).max(2)
            flat = np.ones(off.shape, bool)
            for im in (x, y):
                for c in range(3):
                    flat &= maximum_filter(im[..., c], 5) - minimum_filter(im[..., c], 5) < 24
            h, w = (s // 32 * 32 for s in off.shape)
            means = [im[:h, :w].reshape(h // 32, 32, w // 32, 32, 3).mean((1, 3)) for im in (x, y)]
            block = np.abs(means[0] - means[1]).max(initial=0)
            most = off[flat].max(initial=0)
            print(f"{name:20} {n + 1}: {x.shape[1]:5} x {x.shape[0]:5}  mean {off.mean():5.2f}  over 32: {(off > 32).mean():7.3%}  "
                  f"away from edges {most:3}  blocks {block:5.1f}")
            if a.out:
                theirs.save(os.path.join(out, f"{name}-{n + 1}-pdfium.png"))
                Image.fromarray(off.astype(np.uint8)).save(os.path.join(out, f"{name}-{n + 1}-off.png"))
            else:
                os.remove(to)
            wrong += bool(most > 24 or block > 24) and name not in OTHERWISE
    print("the same pictures" if not wrong else f"{wrong} pages are not the same")
    return bool(wrong)


if __name__ == "__main__":
    sys.exit(main())
