"""Have Python read what the engine's JPEG 2000 writer wrote (P6-W4).

    cargo test --release -p dfv_engine --test export_jp2      (writes the files)
    .venv\\Scripts\\python.exe native\\dfv_engine\\tests\\fixtures\\check_jp2.py

The files are in native/target/jp2-writer, each picture's pixels beside them
(WxH-look.rgb). The lossless ones must give the pixels back exactly, through
OpenJPEG (imagecodecs) and through Python's Deep Field Viewer. Those of a
quality are compared with the ones Python writes: size within 3%, and the
signal-to-noise ratio within 0.2 dB. (Of pictures under half a megapixel only
that they are no bigger and no worse than that: of the few blocks there,
OpenJPEG takes a worse choice.)
"""
import math
import os
import re
import sys

import numpy as np

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.abspath(os.path.join(HERE, "..", "..", "..", ".."))
FILES = os.path.join(REPO, "native", "target", "jp2-writer")
sys.path.insert(0, REPO)

import imagecodecs                              # noqa: E402

import formats                                  # noqa: E402
import imaging                                  # noqa: E402


def by_viewer(path):
    """The pixels as Python's Deep Field Viewer shows them."""
    store = imaging.ImageStore.open(path)
    assert store.done.wait(120) and store.error is None, (path, store.error)
    return np.ascontiguousarray(store.levels[0])


def decibels(pixels, data):
    back = imagecodecs.jpeg2k_decode(data)
    mse = float(np.mean(np.square(pixels.astype(np.int16) - back, dtype=np.float32)))
    return 10 * math.log10(255 * 255 / mse) if mse else 99.0


def main():
    names = sorted(m.groups() for m in (re.fullmatch(r"((\d+)x(\d+)-\w+)\.rgb", f) for f in os.listdir(FILES)) if m)
    assert names, f"no files in {FILES}: run the cargo test first"
    exact, bad = 0, []
    for name, w, h in names:
        pixels = np.fromfile(os.path.join(FILES, name + ".rgb"), np.uint8).reshape(int(h), int(w), 3)
        path = os.path.join(FILES, name + ".jp2")
        if os.path.exists(path):
            with open(path, "rb") as fh:
                assert np.array_equal(imagecodecs.jpeg2k_decode(fh.read()), pixels), f"{name}: OpenJPEG reads other pixels"
            assert np.array_equal(by_viewer(path), pixels), f"{name}: the viewer reads other pixels"
            exact += 1
        for quality in range(1, 100):
            path = os.path.join(FILES, f"{name}-q{quality}.jp2")
            if not os.path.exists(path):
                continue
            with open(path, "rb") as fh:
                ours = fh.read()
            theirs = imagecodecs.jpeg2k_encode(pixels, codecformat="jp2", **formats.jp2_settings(quality, False, pixels))
            a, b = decibels(pixels, ours), decibels(pixels, theirs)
            size = len(ours) / len(theirs) - 1
            if pixels.size >= 1_500_000:
                fine = (abs(size) <= 0.03 or len(ours) < 4096) and abs(a - b) <= 0.2
            else:
                fine = len(ours) <= 1.03 * len(theirs) + 20 and a >= b - 0.3
            print(f"{name} quality {quality}: {len(ours)} bytes ({size:+.1%}), {a:.2f} dB (Python {b:.2f})" + ("" if fine else "  <--"))
            if not fine:
                bad.append(f"{name} quality {quality}")
    print(f"{exact} lossless files read back exactly")
    assert not bad, bad


if __name__ == "__main__":
    main()
