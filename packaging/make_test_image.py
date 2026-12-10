"""Write a test TIFF shaped like the big telescope images (8-bit RGB, deflate,
128-row strips, horizontal predictor) for the build's self-test.

    python make_test_image.py out.tif [width height]
"""
import sys

import numpy as np
import tifffile

path = sys.argv[1]
w, h = (int(v) for v in sys.argv[2:4]) if len(sys.argv) >= 4 else (12000, 8000)
y, x = np.mgrid[0:h, 0:w]
img = np.empty((h, w, 3), np.uint8)
img[..., 0] = (x * 255 // max(1, w - 1)).astype(np.uint8)
img[..., 1] = (y * 255 // max(1, h - 1)).astype(np.uint8)
img[..., 2] = ((x // 64 + y // 64) % 2 * 255).astype(np.uint8)
tifffile.imwrite(path, img, photometric="rgb", compression="zlib", predictor=True,
                 rowsperstrip=128, bigtiff=True)
print(f"wrote {path}: {w}x{h}")
