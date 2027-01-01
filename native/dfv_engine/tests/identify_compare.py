"""What formats.identify says about every file in a folder, for the Rust test
`identify::same_kinds_as_python` (design T5, optional).

    python identify_compare.py <repository> <folder>

First it writes samples into the folder, named gen_*, the way
tests/test_every_format.py makes its samples (Pillow, imagecodecs, tifffile;
a sample whose writer is missing here is skipped and named on stderr). Then it
prints one line per file in the folder: name, a tab, and the kind
formats.identify gives (None for None). Run it with the repository's
.venv Python."""
import os
import struct
import sys

repo, folder = sys.argv[1], sys.argv[2]
sys.path.insert(0, os.path.abspath(repo))

import formats              # noqa: E402
import numpy as np          # noqa: E402

H, W = 64, 96
rng = np.random.default_rng(3)
pic = rng.integers(0, 256, (H, W, 3), dtype=np.uint8)
grey = pic[:, :, 1].copy()
bw = grey > 127


def pillow(mode, **kw):
    def write(path):
        from PIL import Image
        img = Image.fromarray({"rgb": pic, "grey": grey, "bw": bw, "icon": pic[:32, :32],
                               "float": grey.astype(np.float32) / 255}[mode])
        if mode == "rgb" and kw.get("format") == "BLP":
            img = img.quantize(64)
        img.save(path, **kw)
    return write


def codec(name, *args, **kw):
    def write(path):
        import imagecodecs
        with open(path, "wb") as fh:
            fh.write(bytes(getattr(imagecodecs, name)(*args, **kw)))
    return write


def tiff(**kw):
    def write(path):
        import tifffile
        tifffile.imwrite(path, pic, photometric="rgb", **kw)
    return write


def raw_bytes(blob):
    def write(path):
        with open(path, "wb") as fh:
            fh.write(blob)
    return write


def cursor(path):
    pillow("icon", format="ICO", sizes=[(32, 32)])(path)
    with open(path, "r+b") as fh:
        fh.seek(2)
        fh.write(struct.pack("<H", 2))


PSD = b"8BPS" + struct.pack(">H6xHIIHH", 1, 3, H, W, 8, 3) + struct.pack(">III", 0, 0, 0) + b"\0\0"
PAM = b"P7\nWIDTH %d\nHEIGHT %d\nDEPTH 3\nMAXVAL 255\nTUPLTYPE RGB\nENDHDR\n" % (W, H) + pic.tobytes()
RAS = struct.pack(">8I", 0x59A66A95, W, H, 24, W * H * 3, 1, 0, 0) + pic[:, :, ::-1].tobytes()
SVG = (f'<svg xmlns="http://www.w3.org/2000/svg" width="{W}" height="{H}"><rect width="{W}" '
       f'height="{H}" fill="#246"/></svg>').encode()
FITS = b"".join(card.ljust(80).encode() for card in (
    "SIMPLE  =                    T", "BITPIX  =                    8", "NAXIS   =                    2",
    f"NAXIS1  = {W:20d}", f"NAXIS2  = {H:20d}", "END")).ljust(2880) + grey.tobytes()

SAMPLES = {
    ".apng": codec("apng_encode", pic), ".avif": pillow("rgb", format="AVIF"),
    ".blp": pillow("rgb", format="BLP"), ".bmp": pillow("rgb", format="BMP"), ".dib": pillow("rgb", format="DIB"),
    ".btf": tiff(bigtiff=True, compression="zlib"), ".tif": tiff(), ".tiff": tiff(compression="lzw"),
    ".bw": pillow("grey", format="SGI"), ".sgi": pillow("rgb", format="SGI"),
    ".cur": cursor, ".ico": pillow("icon", format="ICO"), ".icns": pillow("icon", format="ICNS"),
    ".pcx": pillow("rgb", format="PCX"), ".dds": pillow("rgb", format="DDS"),
    ".exr": codec("exr_encode", pic.astype(np.float32) / 255),
    ".hdr": codec("rgbe_encode", pic.astype(np.float32) / 255),
    ".fits": raw_bytes(FITS), ".gif": pillow("rgb", format="GIF"),
    ".jxr": codec("jpegxr_encode", pic), ".im": pillow("rgb", format="IM"),
    ".j2k": codec("jpeg2k_encode", pic, codecformat="j2k", reversible=True),
    ".jp2": codec("jpeg2k_encode", pic, codecformat="jp2", reversible=True),
    ".jpg": pillow("rgb", format="JPEG", quality=92), ".jfif": pillow("rgb", format="JPEG"),
    ".jls": codec("jpegls_encode", pic), ".jxl": codec("jpegxl_encode", pic, lossless=True),
    ".msp": pillow("bw", format="MSP"), ".pbm": pillow("bw", format="PPM"), ".pgm": pillow("grey", format="PPM"),
    ".ppm": pillow("rgb", format="PPM"), ".pfm": pillow("float", format="PPM"),
    ".png": pillow("rgb", format="PNG"), ".psd": raw_bytes(PSD), ".pam": raw_bytes(PAM),
    ".qoi": codec("qoi_encode", pic), ".ras": raw_bytes(RAS), ".svg": raw_bytes(SVG),
    ".tga": pillow("rgb", format="TGA"), ".webp": pillow("rgb", format="WEBP", lossless=True),
    ".xbm": pillow("bw", format="XBM"),
    # The same bytes under other names: the name decides only where the bytes can't.
    ".jpg.png": pillow("rgb", format="JPEG"), ".png.jls": pillow("rgb", format="PNG"),
    ".tga.bin": pillow("rgb", format="TGA"), ".pcx.tga": pillow("rgb", format="PCX"),
    ".svg.txt": raw_bytes(SVG),
}
for ext in formats.RAW_EXTS:            # a plain TIFF under each camera name
    SAMPLES[ext] = tiff()
SAMPLES[".two_pages.nef"] = lambda p: (__import__("tifffile").imwrite(p, np.stack([pic, pic]), photometric="rgb"))

for ext, write in SAMPLES.items():
    path = os.path.join(folder, "gen_sample" + ext)
    try:
        write(path)
    except Exception as exc:            # a writer this environment lacks
        print(f"skipped {ext}: {type(exc).__name__}: {exc}", file=sys.stderr)
        if os.path.exists(path):
            os.remove(path)

for name in sorted(os.listdir(folder)):
    print(f"{name}\t{formats.identify(os.path.join(folder, name))}")
