"""Have Python read what the engine's own writers wrote (P6-W1, P6-F16).

    cargo test --release -p dfv_engine --test export_extra      (writes the files)
    .venv\\Scripts\\python.exe native\\dfv_engine\\tests\\fixtures\\check_extra.py

The files are in native/target/extra-writers, each picture's pixels beside
them (WxH-look.rgb). Every one is read by this project's Python reader
(imaging.ImageStore) and by Pillow where it knows the format, and must give the
pixels back exactly. BMP, TGA, PPM and FITS must be the files Python's own
writers make (formats.write_raw, write_fits), and QOI the one the reference
encoder makes (imagecodecs), byte for byte.

The rarer formats: OpenEXR, PCX, Photoshop, DDS and SGI give the pixels back
exactly (the viewer; Pillow, imagecodecs), HDR to its own precision; WBMP and
XBM hold the same black and white, XPM up to 256 colours; ICNS and CUR a
picture of an icon's size exactly. WBMP is read here by its specification, and
by ffmpeg where that is on this PC.

CharLS (imagecodecs) reads the JPEG-LS files, those of tests/jls.rs in
native/target/jls-tests too.
"""
import os
import re
import shutil
import subprocess
import sys
import tempfile

import numpy as np

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.abspath(os.path.join(HERE, "..", "..", "..", ".."))
FILES = os.path.join(REPO, "native", "target", "extra-writers")
JLS = os.path.join(REPO, "native", "target", "jls-tests")
sys.path.insert(0, REPO)

import cv2                                      # noqa: E402
import imagecodecs                              # noqa: E402
from PIL import Image                           # noqa: E402

import formats                                  # noqa: E402
import imaging                                  # noqa: E402

Image.MAX_IMAGE_PIXELS = None
EXTS = ("bmp", "tga", "qoi", "ppm", "pgm", "pam", "pfm", "fits", "jls")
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


def by_charls(path):
    """The samples of a JPEG-LS file, three to a pixel."""
    with open(path, "rb") as fh:
        got = imagecodecs.jpegls_decode(fh.read())
    return got if got.ndim == 3 else np.repeat(got[:, :, None], 3, 2)


RARER = ("exr", "pcx", "psd", "dds", "sgi", "hdr", "wbmp", "xbm", "xpm")
LIMITS = dict(psd=30000, pcx=65534, sgi=65535)


def with_wbmp():
    """An ffmpeg that knows WBMP (from 6.0 on), or None."""
    for folder in os.environ["PATH"].split(os.pathsep):
        program = shutil.which("ffmpeg", path=folder)
        if program and b" wbmp " in subprocess.run([program, "-v", "error", "-nostdin", "-decoders"], capture_output=True, timeout=60).stdout:
            return program
    return None


FFMPEG = with_wbmp()


def light(v):
    """Light for display values from 0 to 1: sRGB's curve undone."""
    return np.where(v <= 0.04045, v / 12.92, ((v + 0.055) / 1.055) ** 2.4)


def data_of(name):
    with open(os.path.join(FILES, name), "rb") as fh:
        return fh.read()


def by_ffmpeg(path, shape):
    """Grey pixels as ffmpeg reads them."""
    out = subprocess.run([FFMPEG, "-v", "error", "-nostdin", "-i", path, "-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "gray", "-"],
                         capture_output=True, timeout=60, check=True).stdout
    return np.frombuffer(out, np.uint8).reshape(shape)


def wbmp(data):
    """True for white, by the specification of type 0."""
    assert data[:2] == b"\0\0"
    at, sides = 2, []
    for _ in range(2):
        n = 0
        while True:
            n = n << 7 | data[at] & 127
            at += 1
            if not data[at - 1] & 128:
                break
        sides.append(n)
    w, h = sides
    rows = np.frombuffer(data, np.uint8, offset=at).reshape(h, (w + 7) // 8)
    return np.unpackbits(rows, axis=1)[:, :w].astype(bool)


def rarer(name, pixels, read):
    """The rarer formats' files of one picture."""
    h, w, _ = pixels.shape
    few = len(np.unique(pixels.reshape(-1, 3), axis=0)) <= 256
    for ext in RARER:
        path = os.path.join(FILES, f"{name}.{ext}")
        if w > LIMITS.get(ext, w):
            assert not os.path.exists(path)
            continue
        read[ext] = read.get(ext, 0) + 1
        what = f"{name}.{ext}"
        if ext in ("exr", "pcx", "psd", "dds", "sgi"):
            assert np.array_equal(by_viewer(path), pixels), f"{what}: the viewer reads other pixels"
        if ext in ("pcx", "psd", "dds", "sgi", "xpm"):
            with Image.open(path) as im:
                got = np.asarray(im.convert("RGB"))
                if ext != "xpm" or few:
                    assert np.array_equal(got, pixels), f"{what}: Pillow reads other pixels"
                else:       # (dithered: near each other from afar)
                    away = np.abs(got.reshape(-1, 3).mean(0) - pixels.reshape(-1, 3).mean(0)).max()
                    assert away < 1, f"{what}: {away} from the picture"
                if ext == "pcx":
                    assert im.info["dpi"] == (300, 300), im.info
                    assert im.mode == ("L" if (pixels == pixels[:, :, :1]).all() else "RGB"), im.mode
                if ext == "psd":
                    sizes = {number: blob for number, _, blob in im.resources}[1005]
                    assert sizes == (300 << 16).to_bytes(4, "big") + b"\0\1\0\1" + (300 << 16).to_bytes(4, "big") + b"\0\1\0\1", sizes
        if ext == "exr":
            got = imagecodecs.exr_decode(data_of(what))
            assert got.dtype == np.float16 and np.array_equal(got, light(pixels / 255.0).astype(np.float32).astype(np.float16)), what
        if ext == "hdr":
            got = imagecodecs.rgbe_decode(data_of(what)).reshape(h, w, 3)
            assert np.array_equal(cv2.imread(path, cv2.IMREAD_UNCHANGED)[:, :, ::-1], got), f"{what}: OpenCV reads other pixels"
            want = light(pixels / 255.0)
            assert (np.abs(got - want) <= want.max(axis=2, keepdims=True) * (0.501 / 128)).all(), what
        if ext in ("wbmp", "xbm"):
            white = wbmp(data_of(f"{name}.wbmp"))
            assert white.shape == (h, w)
            if ext == "xbm":
                with Image.open(path) as im:        # (Pillow shows an XBM the wrong way round: a 1 is black.)
                    assert np.array_equal(np.asarray(im), ~white), what
            elif FFMPEG and w * h > 100:
                assert np.array_equal(by_ffmpeg(path, (h, w)) > 127, white), f"{what}: ffmpeg reads other pixels"
            shades = grey(pixels)
            if ((shades == 0) | (shades == 255)).all():
                assert np.array_equal(white, shades > 127), what
            elif w * h > 1000 and min(w, h) > 16:       # (as bright as the picture, but for what is too dark or bright)
                assert abs(white.mean() * 255 - shades.mean()) < 6, (what, white.mean() * 255, shades.mean())


def rarer_rich():
    """What they keep beyond 8-bit RGB: 301 x 703 pixels of noise."""
    shape = (703, 301)
    rgba = np.fromfile(os.path.join(FILES, "rich.rgba8"), np.uint8).reshape(*shape, 4)
    deep = np.fromfile(os.path.join(FILES, "rich.rgba16"), np.uint16)
    rgb16 = deep[:shape[0] * shape[1] * 3].reshape(*shape, 3)
    for ext in ("dds", "sgi"):
        with Image.open(os.path.join(FILES, "rich." + ext)) as im:
            assert im.mode == "RGBA" and np.array_equal(np.asarray(im), rgba), ext
    a = rgba[:, :, 3:] / 255.0
    got = imagecodecs.exr_decode(data_of("exr-alpha8.exr")).astype(float)
    want = np.concatenate([light(rgba[:, :, :3] / 255.0) * a, a], axis=2)
    assert (np.abs(got - want) <= want / 2047 + 3e-8).all(), "exr-alpha8"
    got = imagecodecs.exr_decode(data_of("exr-16.exr"))
    assert got.dtype == np.float32 and np.allclose(got, light(rgb16 / 65535.0), rtol=2e-7, atol=1e-9), "exr-16"
    got = imagecodecs.exr_decode(data_of("exr-float.exr"))
    assert got.dtype == np.float32 and np.array_equal(got, (rgb16.astype(np.float32) / np.float32(9000) - np.float32(0.5))), "exr-float"
    with Image.open(os.path.join(FILES, "psd-alpha8.psd")) as im:
        assert im.size == shape[::-1] and [l[1] for l in im.layers] == ["RGBA"] and im.layers[0][0] == "Layer 1", im.layers
        im.frame = 0        # (Pillow starts at the flat picture and calls that 1 as well.)
        im.seek(1)
        assert np.array_equal(np.asarray(im.convert("RGBA")), rgba), "the layer of psd-alpha8"
    white = rgba[:, :, :3] * a + 255 * (1 - a)
    assert np.abs(by_viewer(os.path.join(FILES, "psd-alpha8.psd")) - white).max() <= 0.51, "psd-alpha8 on white"
    # (1.1.0 shows the upper 8 of the 16 bits.)
    assert np.array_equal(by_viewer(os.path.join(FILES, "psd-16.psd")), rgb16 >> 8), "psd-16"


def packed_icons(path):
    """What an ICNS has for 16 and 32 points without a PNG: the names of all its parts, and the pixels
    by name, ARGB (which Pillow doesn't know) put in the order red, green, blue, opacity."""
    with open(path, "rb") as f:
        data = f.read()
    parts, at = {}, 8
    while at < len(data):
        n = int.from_bytes(data[at + 4:at + 8], "big")
        parts[data[at:at + 4].decode()] = data[at + 8:at + n]
        at += n
    pixels = {}
    for name, side in (("ic05", 32), ("ic04", 16)):
        if name in parts:
            blob, out, at = parts[name], bytearray(), 4
            assert blob[:4] == b"ARGB", (path, name)
            while at < len(blob):
                n = blob[at]
                out += blob[at + 1:at + n + 2] if n < 128 else blob[at + 1:at + 2] * (n - 125)
                at += n + 2 if n < 128 else 2
            assert len(out) == side * side * 4, (path, name, len(out))
            pixels[side] = np.frombuffer(bytes(out), np.uint8).reshape(4, side, side)[[1, 2, 3, 0]].transpose(1, 2, 0)
    return list(parts), pixels


def icons():
    names = sorted(m.groups() for m in (re.fullmatch(r"(icon-(\d+)x(\d+))\.rgb", f) for f in os.listdir(FILES)) if m)
    assert names
    for name, w, h in names:
        w, h = int(w), int(h)
        pixels = np.fromfile(os.path.join(FILES, name + ".rgb"), np.uint8).reshape(h, w, 3)
        for ext in ("cur", "icns"):
            path = os.path.join(FILES, f"{name}.{ext}")
            most = 256 if ext == "cur" else 1024
            side = min(max(w, h), most)
            if ext == "icns":
                side = next(s for s in (16, 32, 64, 128, 256, 512, 1024) if s >= side)
            shown = by_viewer(path)
            assert shown.shape == (side, side, 3), (name, ext, shown.shape)
            assert (w, h) != (side, side) or np.array_equal(shown, pixels), (name, ext)
            with Image.open(path) as im:
                im.load()
                # (Pillow takes a pointer of 256, whose byte says 0, for the smallest.)
                assert im.size[0] == im.size[1] == (min(side, 128) if ext == "cur" else side), (name, ext, im.size)
                assert (w, h) != im.size or np.array_equal(np.asarray(im.convert("RGB")), pixels), (name, ext)
                if ext == "icns":
                    # Never a PNG where macOS doesn't take one in a program's icon; 16 and 32 points twice alike.
                    parts, small = packed_icons(path)
                    assert not {"icp4", "icp5", "icp6"} & set(parts) and {"ic04", "is32", "s8mk"} <= set(parts), (name, parts)
                    assert sorted(small) == [s for s in (16, 32) if s <= side], (name, parts)
                    for s, argb in small.items():
                        with Image.open(path) as other:
                            assert np.array_equal(np.asarray(other.icns.getimage((s, s, 1)).convert("RGBA")), argb), (name, s)
                    sizes = {a * scale for a, _, scale in im.info["sizes"]}
                    assert sizes == {s for s in (16, 32, 64, 128, 256, 512, 1024) if s <= side}, (name, sizes)
                    # The picture in the middle, nothing drawn beside it.
                    drawn = np.asarray(im)[:, :, 3] > 0
                    rows, columns = drawn.any(axis=1).sum(), drawn.any(axis=0).sum()
                    assert max(rows, columns) == side and (rows == columns) == (w == h), (name, rows, columns)
    return len(names)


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
                if ext in ("tga", "jls") and int(w) > 65535:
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
                if ext == "jls":
                    assert np.array_equal(by_charls(path), pixels), f"{name}.jls: CharLS reads other pixels"
                read[ext] += 1
                python = by_python(ext, pixels, folder)
                if python is not None:
                    with open(path, "rb") as fh:
                        assert fh.read() == python, f"{name}.{ext}: not the file Python writes"
                    same[ext] = same.get(ext, 0) + 1
            rarer(name, pixels, read)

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
    rarer_rich()
    print("icons of", icons(), "pictures: cur, icns")
    print("read back:", ", ".join(f"{n} {ext}" for ext, n in read.items()))
    print("byte for byte Python's:", ", ".join(f"{n} {ext}" for ext, n in same.items()))
    print("rich: tga, qoi, pam (8 and 16 bit), ppm and pgm (16 bit), exr, psd, dds, sgi")
    ours = [m.groups() for m in (re.fullmatch(r"((\d+)x(\d+)-(?:grey|rgb)-(8|16))\.jls", f) for f in os.listdir(JLS)) if m]
    assert len(ours) >= 32, f"{len(ours)} files in {JLS}: run the cargo test jls first"
    for name, w, h, bits in ours:
        want = np.fromfile(os.path.join(JLS, name + ".raw"), np.uint8 if bits == "8" else np.uint16)
        got = by_charls(os.path.join(JLS, name + ".jls"))
        assert got.dtype == want.dtype and np.array_equal(got, want.reshape(int(h), int(w), 3)), f"{name}: CharLS reads other pixels"
    print(len(ours), "JPEG-LS files of 8 and 16 bits, colour and grey: CharLS reads every sample as it was")


if __name__ == "__main__":
    main()
