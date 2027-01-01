"""Have poppler, the PDF reader of most Linux desktops, draw the PDFs that
tests/export_pdf.rs wrote (P6-W3, P6-S5).

    python3 native/ci/check_pdf_poppler.py      (after run_tests.py run; needs poppler-utils)

As check_pdf.py does with pdfium: `turned.pdf` holds a JPEG as it is and turned
in each way of EXIF, all drawn upright; `several.pdf` holds pages of many sizes,
as JPEG and without loss (their colour profiles are made up: poppler warns of
them, and draws). Poppler lets every picture stand one dot over its edge, so at
one dot for each pixel no picture comes out as it is. Each page is drawn five
dots to a pixel, where poppler doesn't smooth, and the middle ones are taken: a
lossless page must have the picture's pixels, a turned one the upright one's.
A page is 3 points wide and high at least; a smaller picture stands in its lower
left corner, as big as it is at its ppi.
"""
import os
import re
import subprocess
import sys
import tempfile

FILES = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "target", "extra-writers")
SIZES = [(1, 1), (2, 3), (333, 211), (1, 999), (999, 1), (2001, 1503), (65500, 9), (65536, 2)]
DOTS = 5


def picture(name):
    with open(os.path.join(FILES, name), "rb") as fh:
        return fh.read()


def shares(name):
    """Of each page the part of its width and of its height that the picture has."""
    data = picture(name)
    boxes = re.findall(rb"/MediaBox \[0 0 ([\d.]+) ([\d.]+)\]", data)
    places = re.findall(rb"^q ([\d.]+) 0\.0+ 0\.0+ ([\d.]+) 0\.0+ 0\.0+ cm", data, re.M)
    assert len(boxes) == len(places), (len(boxes), len(places))
    return [(float(pw) / float(w), float(ph) / float(h)) for (w, h), (pw, ph) in zip(boxes, places)]


def draw(name, page, w, h, folder, share=(1, 1)):
    """The page's picture of w x h pixels."""
    root = os.path.join(folder, "page")
    dots_w, dots_h = round(w * DOTS / share[0]), round(h * DOTS / share[1])
    subprocess.run(["pdftoppm", "-f", str(page), "-l", str(page), "-singlefile", "-scale-to-x", str(dots_w), "-scale-to-y", str(dots_h),
                    os.path.join(FILES, name), root], check=True, stderr=subprocess.DEVNULL)
    # The middle of each column and row, from the page's left and lower edge.
    columns = [int((x + 0.5) * dots_w * share[0] / w) for x in range(w)]
    rows = [dots_h - 1 - int((h - y - 0.5) * dots_h * share[1] / h) for y in range(h)]
    with open(root + ".ppm", "rb") as fh:
        head = [fh.readline() for _ in range(3)]
        assert head == [b"P6\n", b"%d %d\n" % (dots_w, dots_h), b"255\n"], head
        out = bytearray()
        for y in rows:
            fh.seek(sum(map(len, head)) + y * dots_w * 3)
            row = fh.read(dots_w * 3)
            assert len(row) == dots_w * 3
            out += b"".join([row[x * 3:x * 3 + 3] for x in columns])
    return bytes(out)


def apart(a, b):
    """The mean and the largest difference."""
    assert len(a) == len(b)
    far = [abs(p - q) for p, q in zip(a, b)] if a != b else [0]
    return sum(far) / len(far), max(far)


def turned(pixels, w, h, turn):
    """The picture as EXIF's `turn` shows it."""
    at = [pixels[i:i + 3] for i in range(0, len(pixels), 3)]
    rows = [at[y * w:y * w + w] for y in range(h)]
    if turn in (5, 6, 7, 8):
        rows = [list(column) for column in zip(*rows)]      # over the main diagonal
    if turn in (2, 3, 6, 7):
        rows = [row[::-1] for row in rows]
    if turn in (3, 4, 7, 8):
        rows = rows[::-1]
    return len(rows[0]), len(rows), b"".join(b"".join(row) for row in rows)


def main():
    print(subprocess.run(["pdftoppm", "-v"], capture_output=True, text=True).stderr.splitlines()[0])
    wrong = 0

    def held(what, a, b, most_mean):
        nonlocal wrong
        mean, most = apart(a, b)
        good = mean <= most_mean
        wrong += not good
        print(f"{'' if good else '::error::'}{what}: {mean:.2f} levels on average, {most} at most")

    with tempfile.TemporaryDirectory() as folder:
        w, h = 240, 160
        upright = draw("turned.pdf", 1, w, h, folder)
        held("turned.pdf, as it is", upright, picture("turned.rgb"), 3)
        for turn in range(1, 10):
            to_w, to_h, want = turned(upright, w, h, turn if turn < 9 else 1)
            held(f"turned.pdf, turn {turn}", draw("turned.pdf", turn + 1, to_w, to_h, folder), want, 0)
        page, places = 0, shares("several.pdf")
        for w, h in SIZES:
            for lossless in (True,) if w > 65500 else (False, True):
                page += 1
                held(f"several.pdf, page {page}, {w} x {h}, {'lossless' if lossless else 'JPEG'}",
                     draw("several.pdf", page, w, h, folder, places[page - 1]), picture(f"pdf-{w}x{h}.rgb"), 0 if lossless else 3)
    return 1 if wrong else 0


if __name__ == "__main__":
    sys.exit(main())
