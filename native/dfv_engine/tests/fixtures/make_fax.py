"""Fax strips for tests/fax.rs (PHASE6_DESIGN F3), for make.py (`make`).

libtiff writes them, through Pillow, from pictures that are known: every coding
that a TIFF names, both bit orders, widths from 1 to 20,000. It reads Group 3
and 4 back as they were, which is looked at here; but 4.7.2 loses the last row
of some of its own strips of compression 2, and most rows of 32771's. Into <out>:

  fax.json        the pictures and the strips: where each is in the two files below
  fax_strips.bin  the strips, as they stand in the TIFF
  fax_rows.bin    the pictures' rows, packed: 1 (black) is a run of the black codes

By itself it writes the pages that the decoder is timed on (A4 at 600 dpi: text,
a halftone, noise, a blank page) into a folder, as TIFFs and as packed rows:

    .venv\\Scripts\\python.exe native\\dfv_engine\\tests\\fixtures\\make_fax.py DIR
"""
import io
import json
import os
import sys

WIDTHS = (1, 2, 3, 5, 7, 8, 9, 15, 16, 17, 31, 32, 33, 63, 64, 65, 100, 127, 128, 129, 191, 192, 200, 511, 1000, 1728,
          2048, 2550, 2623, 2624, 2625, 4960, 4967, 9921, 19999, 20000)
ROWS = 24
# The compression in Pillow's words and in the TIFF's, and T4Options.
CODINGS = (("tiff_ccitt", 2, 0), ("tiff_raw_16", 32771, 0), ("group3", 3, 0), ("group3", 3, 4), ("group3", 3, 1),
           ("group3", 3, 5), ("group4", 4, 0))
A4 = (4960, 7016)


def text(np, w, h, size):
    """A page of words, black (True) on white."""
    from PIL import Image, ImageDraw, ImageFont
    page = Image.new("L", (w, h), 255)
    draw, font = ImageDraw.Draw(page), ImageFont.load_default(size)
    words = ("the scan of a letter is read line by line, and what the line above has shown is most of what "
             "there is to say about the next; Groups 3 & 4 (1980, 1984) send no more than that.").split()
    rng = np.random.default_rng(size)
    edge = w // 12
    y = h // 14
    while y < h - h // 14:
        line = " ".join(words[k] for k in rng.integers(0, len(words), 40))
        while len(line) > 1 and draw.textlength(line, font=font) > w - 2 * edge:
            line = line[:-1]
        if rng.integers(0, 9):
            draw.text((edge, y), line, fill=0, font=font)
        y += max(1, int(size * 1.35))
    return np.asarray(page) < 128


def halftone(np, w, h, cell=8):
    """A smooth picture as a printer draws it: round dots on a grid that is turned by 45 degrees."""
    y, x = np.mgrid[:h, :w].astype(np.float32)
    grey = 0.5 + 0.45 * np.sin(x / 311 + 1) * np.cos(y / 457)
    turn = np.pi / cell / np.sqrt(2)
    return grey > 0.5 + 0.25 * (np.cos((x + y) * turn) + np.cos((x - y) * turn))


def pictures(np, w):
    """The small pictures of a width: (name, black pixels as a (rows, w) array)."""
    rng = np.random.default_rng(w)
    yield "white", np.zeros((3, w), bool)
    yield "black", np.ones((3, w), bool)
    yield "text", text(np, max(w, 60), 14 + ROWS * 2, 12)[8:8 + ROWS, :w]
    yield "halftone", halftone(np, w, ROWS)
    yield "noise", rng.random((ROWS, w)) < 0.5
    # Runs of every length up to the width, each colour first and last.
    lengths = np.concatenate([np.arange(1, w + 1) if w < 2700 else np.r_[1:2700, 5119:5122, 5183:5186], rng.integers(1, 70, 60)])
    runs = np.repeat(np.arange(2 * len(lengths)) & 1, np.repeat(rng.permutation(lengths), 2)).astype(bool)
    rows = min(400, -(-len(runs) // w))
    runs = np.resize(runs, rows * w).reshape(rows, w)
    yield "runs", runs
    yield "edges", np.concatenate([runs[:8] ^ (np.arange(w) < k) for k in (1, max(1, w - 1))])


def tiff(Image, black, compression, options, lsb):
    """`black` as a TIFF of one strip. The black codes are for its 1s; that it says 1 is white
    (PhotometricInterpretation 1) saves Pillow turning them one by one, and the strip is the same."""
    tags = {278: black.shape[0]}
    if options:
        tags[292] = options
    if lsb:
        tags[266] = 2
    blob = io.BytesIO()
    Image.fromarray(black).save(blob, "TIFF", compression=compression, tiffinfo=tags)
    return blob.getvalue()


def strip_of(np, Image, black, compression, code, options, lsb):
    blob = tiff(Image, black, compression, options, lsb)
    with Image.open(io.BytesIO(blob)) as im:
        tags = im.tag_v2
        got = (tags[259], tags.get(292, 0), tags.get(266, 1), tags[262], len(tags[273]))
        assert got == (code, options, 2 if lsb else 1, 1, 1), (got, compression, options, lsb)
        if code in (3, 4):
            assert np.array_equal(np.asarray(im), black), (black.shape, compression, options, lsb)
        return blob[tags[273][0]:tags[273][0] + tags[279][0]]


def make(out, np, Image):
    index, strips, rows = [], bytearray(), bytearray()
    for w in WIDTHS:
        for name, black in pictures(np, w):
            packed = np.packbits(black, axis=1).tobytes()
            picture = {"name": f"{name}_{w}", "width": w, "rows": len(black), "at": len(rows), "strips": []}
            rows += packed
            for compression, code, options in CODINGS:
                for lsb in (False, True):
                    strip = strip_of(np, Image, black, compression, code, options, lsb)
                    picture["strips"].append([code, options, int(lsb), len(strips), len(strip)])
                    strips += strip
            index.append(picture)
    for name, data in (("fax_strips.bin", strips), ("fax_rows.bin", rows)):
        with open(os.path.join(out, name), "wb") as fh:
            fh.write(data)
    with open(os.path.join(out, "fax.json"), "w", encoding="utf-8", newline="\n") as fh:
        json.dump(index, fh)


def pages(folder, np, Image):
    os.makedirs(folder, exist_ok=True)
    w, h = A4
    for name, black in (("text", text(np, w, h, 92)), ("halftone", halftone(np, w, h)),
                        ("noise", np.random.default_rng(1).random((h, w)) < 0.5), ("blank", np.zeros((h, w), bool))):
        with open(os.path.join(folder, name + ".rows"), "wb") as fh:
            fh.write(np.packbits(black, axis=1).tobytes())
        for compression, code, options in CODINGS:
            if code != 32771 and options != 4:
                blob = tiff(Image, black, compression, options, False)
                with open(os.path.join(folder, f"{name}_{code}_{options}.tif"), "wb") as fh:
                    fh.write(blob)
                print(f"{name:9} compression {code}, options {options}: {len(blob):9} bytes")


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    import numpy
    from PIL import Image as image
    pages(sys.argv[1], numpy, image)
