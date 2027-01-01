"""Have another reader (pdfium) draw the PDFs that the engine wrote (P6-W3).

    cargo test --release -p dfv_engine --test export_pdf        (writes the files)
    python native\\dfv_engine\\tests\\fixtures\\check_pdf.py

With any Python that has pypdfium2, Pillow and numpy; this project's own
environment has no PDF reader. `turned.pdf` holds turned.jpg as it is, then as
if EXIF said each of 1 to 9 (9 means nothing): every page must be drawn as
Pillow turns the picture. `several.pdf` holds JPEG and lossless pages of many
sizes: they must be as big as the pictures are at their ppi (but 3 points at
least), and the lossless pictures come out as they went in.
"""
import os

import numpy as np
import pypdfium2 as pdfium
import pypdfium2.raw as raw
from PIL import Image

FILES = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "..", "target", "extra-writers")
T = Image.Transpose
TURNS = {2: T.FLIP_LEFT_RIGHT, 3: T.ROTATE_180, 4: T.FLIP_TOP_BOTTOM, 5: T.TRANSPOSE,
         6: T.ROTATE_270, 7: T.TRANSVERSE, 8: T.ROTATE_90}


def main():
    upright = Image.open(os.path.join(FILES, "turned.jpg")).convert("RGB")
    document = pdfium.PdfDocument(os.path.join(FILES, "turned.pdf"))
    assert len(document) == 10
    for turn, page in enumerate(document):
        want = np.asarray(upright.transpose(TURNS[turn]) if turn in TURNS else upright).astype(int)
        got = np.asarray(page.render(scale=1).to_pil().convert("RGB")).astype(int)
        assert got.shape == want.shape, (turn, got.shape, want.shape)
        # (Drawn with its own smoothing: alike, not equal.)
        far = np.abs(got - want).mean()
        assert far < 3, f"turn {turn}: {far:.1f} levels off"

    document = pdfium.PdfDocument(os.path.join(FILES, "several.pdf"))
    ppis = [96.0, 300.0, 72.0, 254.0, 300.0, 300.0, 72.0, 100.0]
    pages = 0
    for i, (w, h) in enumerate([(1, 1), (2, 3), (333, 211), (1, 999), (999, 1), (2001, 1503), (65500, 9), (65536, 2)]):
        for lossless in ((True,) if w > 65500 else (False, True)):
            page = document[pages]
            pages += 1
            unit = max(1, np.ceil(max(w, h) * 72 / ppis[i] / 14400))    # (/UserUnit, which pdfium leaves out)
            for points, pixels in zip(page.get_size(), (w, h)):
                assert abs(points - max(3, pixels * 72 / ppis[i] / unit)) < 0.001, (w, h, page.get_size())
            (image,) = page.get_objects(filter=[raw.FPDF_PAGEOBJ_IMAGE])
            assert (image.get_metadata().width, image.get_metadata().height) == (w, h)
            if lossless:
                pixels = np.asarray(image.get_bitmap().to_pil().convert("RGB"))
                name = os.path.join(FILES, f"pdf-{w}x{h}.rgb")
                assert np.array_equal(pixels, np.fromfile(name, np.uint8).reshape(h, w, 3)), (w, h)
    assert len(document) == pages
    print(f"pdfium: 10 pages of turned.pdf upright, {pages} pages of several.pdf as big and exact as they should be")


if __name__ == "__main__":
    main()
