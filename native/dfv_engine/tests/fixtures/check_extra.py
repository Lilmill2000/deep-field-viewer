"""Have Python read what the engine's own writers wrote (P6-W1).

    cargo test --release -p dfv_engine --test export_extra      (writes the files)
    .venv\\Scripts\\python.exe native\\dfv_engine\\tests\\fixtures\\check_extra.py

The files are in native/target/extra-writers, each picture's pixels beside
them (WxH-look.rgb). Every one is read by this project's Python reader
(imaging.ImageStore) and by Pillow where it knows the format, and must give the
pixels back exactly. BMP, TGA, PPM and FITS must be the files Python's own
writers make (formats.write_raw, write_fits), and QOI the one the reference
encoder makes (imagecodecs), byte for byte.
"""
import os
import re
import sys
import tempfile

import numpy as np

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.abspath(os.path.join(HERE, "..", "..", "..", ".."))
FILES = os.path.join(REPO, "native", "target", "extra-writers")
sys.path.insert(0, REPO)

import imagecodecs                              # noqa: E402
from PIL import Image                           # noqa: E402

import formats                                  # noqa: E402
import imaging                                  # noqa: E402

Image.MAX_IMAGE_PIXELS = None
EXTS = ("bmp", "tga", "qoi", "ppm", "pgm", "pam", "pfm", "fits")
PILLOW = ("bmp", "tga", "qoi", "ppm", "pgm")    # (it reads no PAM or colour PFM, and one plane of a FITS cube)


def by_viewer(path):
    """The pixels as Python's Deep Field Viewer shows them."""
    store = imaging.ImageStore.open(path)
    assert store.done.wait(120) and store.error is None, (path, store.error)
    return np.ascontiguousarray(store.levels[0])


def by_python(ext, pixels, folder):
    """The file Python's own writer makes, or None where it has none."""
    path = os.path.join(folder, "python." + ext)
    if ext in formats.RAW_KEYS:
        if ext == "bmp" or max(pixels.shape) <= 65535:
            formats.write_raw(ext, path, pixels, ppi=300.0)
    elif ext == "fits":
        formats.write_fits(path, pixels)
    elif ext == "qoi":
        return bytes(imagecodecs.qoi_encode(np.ascontiguousarray(pixels)))
    if not os.path.exists(path):
        return None
    with open(path, "rb") as fh:
        data = fh.read()
    os.remove(path)
    return data


def grey(pixels):
    return np.asarray(Image.fromarray(pixels).convert("L"))


def main():
    names = sorted(m.groups() for m in (re.fullmatch(r"((\d+)x(\d+)-\w+)\.rgb", f) for f in os.listdir(FILES)) if m)
    assert names, f"no files in {FILES}: run the cargo test first"
    read = {ext: 0 for ext in EXTS}
    same = {}
    with tempfile.TemporaryDirectory(prefix="dfv-extra-") as folder:
        for name, w, h in names:
            pixels = np.fromfile(os.path.join(FILES, name + ".rgb"), np.uint8).reshape(int(h), int(w), 3)
            for ext in EXTS:
                path = os.path.join(FILES, f"{name}.{ext}")
                if ext == "tga" and int(w) > 65535:
                    assert not os.path.exists(path)
                    continue
                want = np.repeat(grey(pixels)[:, :, None], 3, 2) if ext == "pgm" else pixels
                assert np.array_equal(by_viewer(path), want), f"{name}.{ext}: the viewer reads other pixels"
                if ext in PILLOW:
                    with Image.open(path) as im:
                        assert im.mode == ("L" if ext == "pgm" else "RGB"), (name, ext, im.mode)
                        assert np.array_equal(np.asarray(im.convert("RGB")), want), f"{name}.{ext}: Pillow reads other pixels"
                        if ext == "bmp":
                            assert abs(im.info["dpi"][0] - 300) < 0.02, im.info
                read[ext] += 1
                python = by_python(ext, pixels, folder)
                if python is not None:
                    with open(path, "rb") as fh:
                        assert fh.read() == python, f"{name}.{ext}: not the file Python writes"
                    same[ext] = same.get(ext, 0) + 1

    # The rich road's files: 301 x 703.
    shape = (703, 301)
    rgba = np.fromfile(os.path.join(FILES, "rich.rgba8"), np.uint8).reshape(*shape, 4)
    for ext in ("tga", "qoi"):
        with Image.open(os.path.join(FILES, "rich." + ext)) as im:
            assert im.mode == "RGBA" and np.array_equal(np.asarray(im), rgba), ext
    assert open(os.path.join(FILES, "rich.qoi"), "rb").read() == bytes(imagecodecs.qoi_encode(rgba))
    for name, kind, raw in (("rich8.pam", np.uint8, "rich.rgba8"), ("rich16.pam", np.uint16, "rich.rgba16")):
        with open(os.path.join(FILES, name), "rb") as fh:
            data = fh.read()
        want = np.fromfile(os.path.join(FILES, raw), kind).reshape(*shape, 4)
        header, _, body = data.partition(b"ENDHDR\n")
        assert b"TUPLTYPE RGB_ALPHA\n" in header
        assert np.array_equal(np.frombuffer(body, np.dtype(kind).newbyteorder(">")).reshape(*shape, 4), want), name
        by_viewer(os.path.join(FILES, name))
    wide = np.fromfile(os.path.join(FILES, "rich.rgb16"), np.uint16).reshape(*shape, 3)
    shown = by_viewer(os.path.join(FILES, "rich16.ppm")).astype(int)
    assert np.abs(shown - wide / 257.0).max() <= 0.51, "rich16.ppm"
    with Image.open(os.path.join(FILES, "rich16.pgm")) as im:
        weights = wide.astype(np.uint64) @ np.array([19595, 38470, 7471], np.uint64)
        assert np.array_equal(np.asarray(im).astype(np.uint64), (weights + 0x8000) >> 16), "rich16.pgm"
    print("read back exactly:", ", ".join(f"{n} {ext}" for ext, n in read.items()))
    print("byte for byte Python's:", ", ".join(f"{n} {ext}" for ext, n in same.items()))
    print("rich: tga, qoi, pam (8 and 16 bit), ppm and pgm (16 bit)")


if __name__ == "__main__":
    main()
