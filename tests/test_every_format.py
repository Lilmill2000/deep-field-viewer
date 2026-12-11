"""Every extension the app says it reads (formats.READ_EXTS) still opens, now that
Pillow is only allowed the readers on formats.PILLOW_FORMATS. One small sample is
generated per extension; the few that can't be generated are listed by name, so
a new extension added to READ_EXTS has to be dealt with here."""
import os
import struct

import imagecodecs
import tifffile
from PIL import Image

from _util import formats, im, np, opened, photo, tmp, write_fits

H, W = 64, 96
pic = photo(H, W, seed=3)
grey = pic[:, :, 1].copy()
bw = grey > 127


def pil(mode_image, **kw):
    return lambda path: mode_image.save(path, **kw)


def data(blob):
    def write(path):
        with open(path, "wb") as fh:
            fh.write(bytes(blob))
    return write


rgb_image, grey_image, bw_image = Image.fromarray(pic), Image.fromarray(grey), Image.fromarray(bw)
jpeg, tiff = pil(rgb_image, format="JPEG", quality=92), lambda p: tifffile.imwrite(p, pic, photometric="rgb")
big_tiff = lambda p: tifffile.imwrite(p, pic, photometric="rgb", bigtiff=True, compression="zlib")   # noqa: E731
j2k = data(imagecodecs.jpeg2k_encode(pic, codecformat="j2k", reversible=True))
jp2 = data(imagecodecs.jpeg2k_encode(pic, codecformat="jp2", reversible=True))
jxr = data(imagecodecs.jpegxr_encode(pic))
fits = lambda p: write_fits(p, np.moveaxis(pic[::-1], 2, 0))                                           # noqa: E731


def psd(path):
    """A flat 8-bit RGB Photoshop file: header, three empty sections, raw planes."""
    with open(path, "wb") as fh:
        fh.write(b"8BPS" + struct.pack(">H6xHIIHH", 1, 3, H, W, 8, 3) + struct.pack(">III", 0, 0, 0)
                 + struct.pack(">H", 0) + np.moveaxis(pic, 2, 0).tobytes())


def psb(path):
    """The same as a "large document" (version 2): its layer section is counted in 64 bits."""
    with open(path, "wb") as fh:
        fh.write(b"8BPS" + struct.pack(">H6xHIIHH", 2, 3, H, W, 8, 3) + struct.pack(">IIQ", 0, 0, 0)
                 + struct.pack(">H", 0) + np.moveaxis(pic, 2, 0).tobytes())


def pam(path):
    with open(path, "wb") as fh:
        fh.write(b"P7\nWIDTH %d\nHEIGHT %d\nDEPTH 3\nMAXVAL 255\nTUPLTYPE RGB\nENDHDR\n" % (W, H) + pic.tobytes())


def sun_raster(path):
    """Sun raster, 24 bits, stored blue-green-red."""
    with open(path, "wb") as fh:
        fh.write(struct.pack(">8I", 0x59A66A95, W, H, 24, W * H * 3, 1, 0, 0) + pic[:, :, ::-1].tobytes())


def dcx(path):
    """A DCX is a list of PCX pages: magic number, table of offsets, the pages."""
    page = tmp("page.pcx")
    rgb_image.save(page)
    with open(page, "rb") as fh:
        body = fh.read()
    with open(path, "wb") as fh:
        fh.write(struct.pack("<I", 987654321) + struct.pack("<II", 4 + 4 * 1024, 0) + bytes(4 * 1022) + body)


def cursor(path):
    """A Windows cursor: an icon file with type 2 and a hot spot."""
    Image.fromarray(pic[:32, :32]).convert("RGBA").save(path, format="ICO", sizes=[(32, 32)], bitmap_format="bmp")
    with open(path, "r+b") as fh:
        fh.seek(2)
        fh.write(struct.pack("<H", 2))
        fh.seek(10)
        fh.write(struct.pack("<HH", 0, 0))


def photo_cd(path):
    """Kodak Photo CD: the marker at byte 2048, then the 768 x 512 base image
    (luma rows with half-size chroma between them) from sector 96 on."""
    with open(path, "wb") as fh:
        fh.write(bytes(2048) + b"PCD_IPI" + bytes(96 * 2048 - 2048 - 7) + bytes([128]) * (768 * 512 * 3 // 2))


def xpm(path):
    colours = {"a": "#C83232", "b": "#32C832", "c": "#3232C8", "d": "#FFFFFF"}
    rows = ["".join("abcd"[(x // 8 + y // 8) % 4] for x in range(W)) for y in range(H)]
    text = "/* XPM */\nstatic char *sample[] = {\n" + f'"{W} {H} {len(colours)} 1",\n'
    text += "".join(f'"{key} c {value}",\n' for key, value in colours.items())
    text += ",\n".join(f'"{row}"' for row in rows) + "\n};\n"
    with open(path, "w", encoding="ascii") as fh:
        fh.write(text)


SVG = (f'<svg xmlns="http://www.w3.org/2000/svg" width="{W}" height="{H}"><rect width="{W}" height="{H}" '
       f'fill="#246"/><circle cx="40" cy="32" r="20" fill="#fc3"/></svg>').encode()

# extension: (how to write a sample, the size it opens at if not W x H)
SAMPLES = {
    ".apng": (data(imagecodecs.apng_encode(pic)), None),
    ".avif": (pil(rgb_image, format="AVIF"), None),
    ".blp": (pil(rgb_image.quantize(64), format="BLP"), None),
    ".bmp": (pil(rgb_image, format="BMP"), None), ".dib": (pil(rgb_image, format="DIB"), None),
    ".btf": (big_tiff, None), ".tf8": (big_tiff, None), ".tif": (tiff, None), ".tiff": (tiff, None),
    ".bw": (pil(grey_image, format="SGI"), None), ".rgb": (pil(rgb_image, format="SGI"), None),
    ".sgi": (pil(rgb_image, format="SGI"), None),
    ".cur": (cursor, (32, 32)), ".ico": (pil(Image.fromarray(pic[:32, :32]), format="ICO"), (32, 32)),
    ".icns": (pil(Image.fromarray(pic[:64, :64]).convert("RGBA"), format="ICNS"), "any"),   # Pillow adds sizes
    ".dcx": (dcx, None), ".pcx": (pil(rgb_image, format="PCX"), None),
    ".dds": (pil(rgb_image, format="DDS"), None),
    ".exr": (data(imagecodecs.exr_encode(pic.astype(np.float32) / 255)), None),
    ".hdr": (data(imagecodecs.rgbe_encode(pic.astype(np.float32) / 255)), None),
    ".fit": (fits, None), ".fits": (fits, None), ".fts": (fits, None),
    ".gif": (pil(rgb_image, format="GIF"), None),
    ".hdp": (jxr, None), ".jxr": (jxr, None), ".wdp": (jxr, None),
    ".im": (pil(rgb_image, format="IM"), None),
    ".j2c": (j2k, None), ".j2k": (j2k, None), ".jpc": (j2k, None),
    ".jp2": (jp2, None), ".jpf": (jp2, None), ".jpx": (jp2, None),
    ".jfif": (jpeg, None), ".jpe": (jpeg, None), ".jpeg": (jpeg, None), ".jpg": (jpeg, None),
    ".jls": (data(imagecodecs.jpegls_encode(pic)), None),
    ".jxl": (data(imagecodecs.jpegxl_encode(pic, lossless=True)), None),
    ".msp": (pil(bw_image, format="MSP"), None),
    ".pbm": (pil(bw_image, format="PPM"), None), ".pgm": (pil(grey_image, format="PPM"), None),
    ".pnm": (pil(rgb_image, format="PPM"), None), ".ppm": (pil(rgb_image, format="PPM"), None),
    ".pfm": (pil(Image.fromarray(grey.astype(np.float32) / 255), format="PPM"), None),
    ".pcd": (photo_cd, (768, 512)),
    ".png": (pil(rgb_image, format="PNG"), None),
    ".psd": (psd, None), ".psb": (psb, None), ".pam": (pam, None),
    ".qoi": (data(imagecodecs.qoi_encode(pic)), None),
    ".ras": (sun_raster, None),
    ".svg": (data(SVG), (W * 42, H * 42)),      # a small drawing is drawn enlarged, to about 4000 px
    ".tga": (pil(rgb_image, format="TGA"), None),
    ".webp": (pil(rgb_image, format="WEBP", lossless=True), None),
    ".xbm": (pil(bw_image, format="XBM"), None),
    ".xpm": (xpm, None),
}
# Read only through codecs from the Microsoft Store, from files no library here can write.
NOT_GENERATED = set(formats.RAW_EXTS) | {".heic", ".heif"}

assert set(SAMPLES) | NOT_GENERATED == set(formats.READ_EXTS), (
    "no sample for: %s; not in READ_EXTS any more: %s"
    % (sorted(set(formats.READ_EXTS) - set(SAMPLES) - NOT_GENERATED),
       sorted((set(SAMPLES) | NOT_GENERATED) - set(formats.READ_EXTS))))

exact = {".apng", ".bmp", ".dib", ".btf", ".tf8", ".tif", ".tiff", ".rgb", ".sgi", ".dcx", ".pcx", ".dds", ".im",
         ".j2c", ".j2k", ".jpc", ".jp2", ".jpf", ".jpx", ".jls", ".jxl", ".pnm", ".ppm", ".png", ".psd", ".psb",
         ".pam", ".qoi", ".ras", ".tga", ".webp"}
for ext in sorted(SAMPLES):
    write, size = SAMPLES[ext]
    path = tmp("sample" + ext)
    write(path)
    store = opened(path)
    assert size == "any" or (store.width, store.height) == (size or (W, H)), (ext, store.width, store.height,
                                                                              store.how)
    assert store.full.shape == (store.height, store.width, 3) and store.full.dtype == np.uint8
    assert store.full.std() > 0 or ext == ".pcd", f"{ext}: one flat colour ({store.how})"
    if ext in exact:
        assert (store.full == pic).all(), f"{ext}: pixels differ ({store.how})"
    probe = formats.probe_size(path)
    assert probe is None or tuple(probe[:2]) == (store.width, store.height), (ext, probe)
    del store
    os.remove(path)        # and nothing is left holding it
print(f"{len(SAMPLES)} extensions: a generated sample of each opens")

# Camera RAW and HEIC need Microsoft's Store codecs and real camera files, so only this
# much is checked: an ordinary TIFF under such a name opens as the TIFF it is, and a
# file that is no picture at all is called that (with no advice to install a codec
# that would not help).
for ext in sorted(NOT_GENERATED):
    path = tmp("sample" + ext)
    tiff(path)
    store = opened(path)
    assert (store.width, store.height) == (W, H) and (store.full == pic).all(), (ext, store.width, store.height)
    del store
    with open(path, "wb") as fh:
        fh.write(b"not a picture at all " * 40)
    try:
        im.ImageStore.open(path)
    except ValueError as exc:
        assert "isn't a picture" in str(exc) and "Store" not in str(exc), (ext, str(exc)[:200])
    else:
        raise AssertionError(f"{ext}: junk was opened")
    os.remove(path)
print(f"{len(NOT_GENERATED)} camera RAW and HEIC extensions: a plain TIFF under the name opens, junk is "
      "called junk")

# Animations show their first frame. Grey ones come from the decoder as a stack
# (frames, height, width), which must not be taken for rows or colour channels.
frame = np.zeros((90, 160), np.uint8)
frame[:, :80] = 255                                         # frame 0: white left half
for count in (2, 3, 4, 6):
    stack = np.stack([frame] + [np.full_like(frame, 40 * k) for k in range(1, count)])
    for name, blob in ((f"grey{count}.jxl", imagecodecs.jpegxl_encode(stack, lossless=True)),
                       (f"grey{count}.apng", imagecodecs.apng_encode(stack)),
                       (f"grey16_{count}.jxl", imagecodecs.jpegxl_encode(stack.astype(np.uint16) * 257,
                                                                         lossless=True))):
        path = tmp(name)
        data(blob)(path)
        store = opened(path)
        assert (store.width, store.height) == (160, 90), (name, store.width, store.height)
        assert store.full[10, 10].tolist() == [255, 255, 255] and store.full[10, 150].tolist() == [0, 0, 0], name
colour = np.stack([pic, pic[::-1], pic[:, ::-1], pic[::-1, ::-1], pic])
path = tmp("colour5.jxl")
data(imagecodecs.jpegxl_encode(colour, lossless=True))(path)
assert (opened(path).full == pic).all()
print("grey and colour animations (JPEG XL, APNG): the first frame, at the right size")

# The readers Pillow may use are exactly the ones those extensions need.
Image.init()
assert set(formats.PILLOW_FORMATS) <= set(Image.ID), set(formats.PILLOW_FORMATS) - set(Image.ID)
print("ALL OK")
