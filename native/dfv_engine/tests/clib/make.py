"""Makes the two small files beside it, which tests/clib.rs reads (both are committed):

    .venv\\Scripts\\python.exe native\\dfv_engine\\tests\\clib\\make.py

Both hold the picture `picture()` in clib.rs draws: 32x20, red x*8, green
y*8, blue x*y. small.j2k is a lossless JPEG 2000 codestream by Pillow's
OpenJPEG; small.xz the raw bytes as libtiff's LZMA compression stores them
(an .xz stream with a delta filter before LZMA2).
"""
import io
import lzma
from pathlib import Path

import numpy as np
from PIL import Image

HERE = Path(__file__).parent
y, x = np.mgrid[0:20, 0:32]
px = np.dstack([x * 8, y * 8, (x * y) & 255]).astype(np.uint8)
out = io.BytesIO()
Image.fromarray(px).save(out, "JPEG2000", irreversible=False, no_jp2=True, num_resolutions=3)
(HERE / "small.j2k").write_bytes(out.getvalue())
filters = [{"id": lzma.FILTER_DELTA, "dist": 3}, {"id": lzma.FILTER_LZMA2, "preset": 6}]
(HERE / "small.xz").write_bytes(lzma.compress(px.tobytes(), lzma.FORMAT_XZ, lzma.CHECK_CRC32, filters=filters))
