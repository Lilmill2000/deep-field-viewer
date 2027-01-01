"""Have Python read what the engine's JPEG XR writer wrote (P6-F12).

    cargo test --release -p dfv_engine --test jxr            (writes the files)
    .venv\\Scripts\\python.exe native\\dfv_engine\\tests\\fixtures\\check_jxr.py

The files are in native/target/jxr-writer, each picture's pixels beside them
(WxH-look.rgb). The lossless ones must give the pixels back exactly, through
jxrlib (imagecodecs), through Windows' codec and through Python's Deep Field
Viewer; those of a quality must be the same picture for jxrlib and for Windows'
codec, and are compared with the ones Python writes: bytes, and how far the
picture is from what went in (the signal-to-noise ratio).
"""
import math
import os
import re
import sys

import numpy as np

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.abspath(os.path.join(HERE, "..", "..", "..", ".."))
FILES = os.path.join(REPO, "native", "target", "jxr-writer")
sys.path.insert(0, REPO)

import imagecodecs                              # noqa: E402

import formats                                  # noqa: E402
import imaging                                  # noqa: E402


def rgb(a):
    """Three channels of a picture read as grey."""
    return np.repeat(a[..., None], 3, 2) if a.ndim == 2 else a


def by_viewer(path):
    """The pixels as Python's Deep Field Viewer shows them."""
    store = imaging.ImageStore.open(path)
    assert store.done.wait(120) and store.error is None, (path, store.error)
    return np.ascontiguousarray(store.levels[0])


def decibels(pixels, back):
    mse = float(np.mean(np.square(pixels.astype(np.int16) - rgb(back), dtype=np.float32)))
    return 10 * math.log10(255 * 255 / mse) if mse else 99.0


def main():
    names = sorted(m.groups() for m in (re.fullmatch(r"((\d+)x(\d+)-\w+)\.rgb", f) for f in os.listdir(FILES)) if m)
    assert names, f"no files in {FILES}: run the cargo test first"
    exact = lossy = 0
    for name, w, h in names:
        pixels = np.fromfile(os.path.join(FILES, name + ".rgb"), np.uint8).reshape(int(h), int(w), 3)
        path = os.path.join(FILES, name + ".jxr")
        if os.path.exists(path):
            with open(path, "rb") as fh:
                data = fh.read()
            for who, back in (("jxrlib", imagecodecs.jpegxr_decode(data)), ("Windows' codec", imagecodecs.wic_decode(data)),
                              ("the viewer", by_viewer(path))):
                assert np.array_equal(rgb(back), pixels), f"{name}: {who} reads other pixels"
            exact += 1
        for quality in range(1, 100):
            path = os.path.join(FILES, f"{name}-q{quality}.jxr")
            if not os.path.exists(path):
                continue
            with open(path, "rb") as fh:
                ours = fh.read()
            back = imagecodecs.jpegxr_decode(ours)
            assert np.array_equal(back, imagecodecs.wic_decode(ours)), f"{name}, quality {quality}: two pictures in one file"
            settings = formats.jxr_settings(quality)
            if int(w) <= formats.JXR_NARROW and settings["level"] <= 0.5:
                settings["level"] = formats.JXR_NARROW_LEVEL
            theirs = imagecodecs.jpegxr_encode(pixels, **settings)
            a, b = decibels(pixels, back), decibels(pixels, imagecodecs.jpegxr_decode(theirs))
            print(f"{name} quality {quality}: {len(ours)} bytes ({len(ours) / len(theirs) - 1:+.0%}), {a:.2f} dB (Python {b:.2f})")
            lossy += 1
    print(f"{exact} lossless files give their pixels back, {lossy} of a quality are one picture for both readers")
    assert exact and lossy


if __name__ == "__main__":
    main()
