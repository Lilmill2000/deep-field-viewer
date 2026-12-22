"""Have poppler, the PDF reader of most Linux desktops, draw the PDFs that
tests/export_pdf.rs wrote (P6-W3, P6-S5).

    python3 native/ci/check_pdf_poppler.py      (after run_tests.py run; needs poppler-utils)

As check_pdf.py does with pdfium: `turned.pdf` holds a JPEG as it is and turned
in each way of EXIF, all drawn upright; `several.pdf` holds pages of many sizes,
as JPEG and without loss. Drawn at one dot for each pixel, a lossless page must
have the picture's pixels.
"""
import os
import subprocess
import sys
import tempfile

FILES = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "target", "extra-writers")
SIZES = [(1, 1), (2, 3), (333, 211), (1, 999), (999, 1), (2001, 1503), (65500, 9), (65536, 2)]


def read_ppm(path):
    with open(path, "rb") as fh:
        data = fh.read()
    head = data.split(b"\n", 3)
    assert head[0] == b"P6" and head[2] == b"255", head[:3]
    w, h = map(int, head[1].split())
    assert len(head[3]) == w * h * 3
    return w, h, head[3]


def draw(name, page, folder, *more):
    root = os.path.join(folder, "page")
    subprocess.run(["pdftoppm", "-f", str(page), "-l", str(page), "-singlefile", *more, os.path.join(FILES, name), root], check=True)
    return read_ppm(root + ".ppm")


def apart(a, b):
    """The mean and the largest difference."""
    far = [abs(p - q) for p, q in zip(a, b)]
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
    with tempfile.TemporaryDirectory() as folder:
        w, h, upright = draw("turned.pdf", 1, folder, "-r", "72")
        assert (w, h) == (240, 160), (w, h)
        with open(os.path.join(FILES, "turned.rgb"), "rb") as fh:
            mean, most = apart(upright, fh.read())
        print(f"turned.pdf, as it is: {mean:.2f} levels from the picture on average, {most} at most")
        assert mean < 3
        for turn in range(1, 10):
            want = turned(upright, w, h, turn if turn < 9 else 1)
            got = draw("turned.pdf", turn + 1, folder, "-r", "72")
            assert got[:2] == want[:2], (turn, got[:2], want[:2])
            mean, most = apart(got[2], want[2])
            print(f"turned.pdf, turn {turn}: {mean:.2f} on average, {most} at most")
            assert mean < 3, turn

        page = 0
        for w, h in SIZES:
            with open(os.path.join(FILES, f"pdf-{w}x{h}.rgb"), "rb") as fh:
                picture = fh.read()
            for lossless in (True,) if w > 65500 else (False, True):
                page += 1
                got = draw("several.pdf", page, folder, "-scale-to-x", str(w), "-scale-to-y", str(h))
                assert got[:2] == (w, h), (page, got[:2], (w, h))
                mean, most = apart(got[2], picture)
                print(f"several.pdf, page {page}, {w} x {h}, {'lossless' if lossless else 'JPEG'}: {mean:.2f} on average, {most} at most")
                assert most == 0 if lossless else mean < 12, page


if __name__ == "__main__":
    sys.exit(main())
