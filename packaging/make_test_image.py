"""Write a test picture for the build's self-test.

    python make_test_image.py out.tif [width height]
        a TIFF shaped like the big telescope images (8-bit RGB, deflate,
        128-row strips, horizontal predictor), 12000 x 8000 by default
    python make_test_image.py out.fits [width height]
        a 16-bit FITS packed in Rice tiles, as fpack writes them (imagecodecs'
        _cfitsio module unpacks those), 600 x 400 by default
"""
import os
import sys

import numpy as np

path = sys.argv[1]
fits = path.lower().endswith((".fits", ".fit", ".fts"))
default = (600, 400) if fits else (12000, 8000)
w, h = (int(v) for v in sys.argv[2:4]) if len(sys.argv) >= 4 else default
if fits:
    sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "tests"))
    from _util import star_field, write_fits_tiles
    write_fits_tiles(path, np.round(star_field(h, w, peak=30000.0)).astype(np.int16), method="RICE_1")
else:
    import tifffile
    y, x = np.mgrid[0:h, 0:w]
    img = np.empty((h, w, 3), np.uint8)
    img[..., 0] = (x * 255 // max(1, w - 1)).astype(np.uint8)
    img[..., 1] = (y * 255 // max(1, h - 1)).astype(np.uint8)
    img[..., 2] = ((x // 64 + y // 64) % 2 * 255).astype(np.uint8)
    tifffile.imwrite(path, img, photometric="rgb", compression="zlib", predictor=True,
                     rowsperstrip=128, bigtiff=True)
print(f"wrote {path}: {w}x{h}")
