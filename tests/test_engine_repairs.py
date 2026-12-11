"""What the fifth review of the engine found, each kept fixed: pictures inside
icons and tiny FITS tiles that ask for far more than they say, Pillow's memory
counted as it is really held, cut-short and damaged JPEGs with restart markers,
TIFFs whose strips can't back their size, 8-bit Lab TIFFs, 16-bit TGAs, narrow
JPEG XR saves, uncompressed TIFFs read without a mapping, the PNG reader's
memory fallback and the preview cache's bound."""
import io
import os
import struct
import time
import zlib

import numpy as np
import pyvips
import tifffile
from PIL import Image

from _util import (can_delete, formats, im, limit_memory, load, opened, peak_mb, photo, png_file, pyramid_ok,
                   raises, tmp)

limit_memory(6)


def put(name, blob):
    path = tmp(name)
    with open(path, "wb") as fh:
        fh.write(bytes(blob))
    return path


def big_png(width, height):
    """A 1-bit grey PNG of zeros claiming width x height px."""
    row = 1 + -(-width // 8)
    squeeze = zlib.compressobj(9)
    zeros = bytes(row * 256)
    body = b"".join(squeeze.compress(zeros) for _ in range(0, height, 256)) + squeeze.flush()

    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 1, 0, 0, 0, 0))
            + chunk(b"IDAT", body) + chunk(b"IEND", b""))


# -- icons: the picture inside is checked, not the list's size -----------------------------
# (first, while this process is small: what matters is how far its peak memory rises)
inner = big_png(12000, 12000)
ico = struct.pack("<HHH", 0, 1, 1) + struct.pack("<BBBBHHII", 0, 0, 0, 0, 1, 32, len(inner), 22) + inner
dib = struct.pack("<IiiHHIIiiII", 40, 20000, 40000, 1, 32, 0, 0, 0, 0, 0, 0)
ico_dib = struct.pack("<HHH", 0, 1, 1) + struct.pack("<BBBBHHII", 0, 0, 0, 0, 1, 32, len(dib) + 64, 22) + dib + bytes(64)
element = b"ic10" + struct.pack(">I", 8 + len(inner)) + inner
icns = b"icns" + struct.pack(">I", 8 + len(element)) + element
before = peak_mb()
for label, name, blob in (("PNG in an icon", "png.ico", ico), ("bitmap in an icon", "dib.ico", ico_dib),
                          ("PNG in an Apple icon", "png.icns", icns)):
    path = put(name, blob)
    error = raises(formats.Damaged, formats.decode, path, budget=64 << 20)
    assert "far bigger than any icon" in str(error), (label, str(error))
    error = raises(formats.Damaged, im.ImageStore.open, path)
    assert peak_mb() - before < 150, (label, peak_mb() - before)
# An ordinary icon still opens, and its biggest picture is the one shown.
small = io.BytesIO()
Image.fromarray(photo(64, 64)).save(small, "ICO", sizes=[(16, 16), (64, 64)])
store = opened(put("ok.ico", small.getvalue()))
assert (store.width, store.height) == (64, 64) and "ICO" in store.how
print("icons: a picture inside far bigger than an icon is refused before it is decoded")


# -- FITS: a table of one-pixel tiles is a damaged header ---------------------------------
def card(key, value):
    text = f"{key:<8}= {value:>20}" if not isinstance(value, str) or value in "TF" else f"{key:<8}= '{value:<8}'"
    return text.ljust(80).encode()


def hdu(cards):
    return (b"".join(cards) + b"END".ljust(80)).ljust(-(-(len(cards) + 1) * 80 // 2880) * 2880)


def tiled_fits(width, height, tile):
    rows = -(-width // tile) * -(-height // tile)
    first = hdu([card("SIMPLE", "T"), card("BITPIX", 8), card("NAXIS", 0), card("EXTEND", "T")])
    ext = hdu([card("XTENSION", "BINTABLE"), card("BITPIX", 8), card("NAXIS", 2), card("NAXIS1", 1),
               card("NAXIS2", rows), card("PCOUNT", 0), card("GCOUNT", 1), card("TFIELDS", 1),
               card("TTYPE1", "UNCOMPRESSED_DATA"), card("TFORM1", "1B"), card("ZIMAGE", "T"),
               card("ZCMPTYPE", "GZIP_1"), card("ZBITPIX", 8), card("ZNAXIS", 2), card("ZNAXIS1", width),
               card("ZNAXIS2", height), card("ZTILE1", tile), card("ZTILE2", tile)])
    return first + ext + bytes(-(-rows // 2880) * 2880)


started = time.perf_counter()
error = raises(formats.Damaged, im.ImageStore.open, put("pixel_tiles.fits", tiled_fits(2000, 500, 1)))
assert "header is damaged" in str(error) and time.perf_counter() - started < 2, str(error)
store = opened(put("few_pixel_tiles.fits", tiled_fits(300, 200, 1)))     # under the bound: read, in chunks
assert (store.width, store.height) == (300, 200) and "FITS" in store.how
print("FITS: a million one-pixel tiles refused at once; a few thousand still read")

# -- Pillow: what is held, counted ---------------------------------------------------------
# A picture a few pixels wide and a million high costs Pillow a row pointer a row.
tall = put("tall.pbm", b"P4\n8 1000000\n" + bytes(1000000))
raises(formats.TooBig, formats.decode, tall, budget=40 << 20)
assert formats.decode(tall, budget=80 << 20)[0].shape == (1000000, 8, 3)
# Palette with transparency, converted band by band: as Pillow converts it whole.
pal = Image.fromarray(photo(300, 200)).quantize(64)
pal.info["transparency"] = 5
blob = io.BytesIO()
pal.save(blob, "GIF", transparency=5)
path = put("pal.gif", blob.getvalue())
with Image.open(path) as img:
    want = np.asarray(img.convert("RGBA"))
got = formats._read_pillow(path, ".gif", 4, None).pixels
assert got.shape == want.shape and (got == want).all()
# Turned by its EXIF orientation as ImageOps would (on the array now, not in Pillow).
exif = Image.Exif()
exif[0x0112] = 6
blob = io.BytesIO()
Image.fromarray(photo(120, 200)).save(blob, "JPEG", exif=exif.tobytes())
path = put("turned.jpg", blob.getvalue())
from PIL import ImageOps
with Image.open(path) as img:
    want = np.asarray(ImageOps.exif_transpose(img))
got = formats._read_pillow(path, ".jpg", 4, None).pixels
assert got.shape == want.shape == (200, 120, 3) and (got == want).all()
print("Pillow: a row's own cost counted, pictures converted band by band as Pillow would whole")

# -- JPEG with restart markers, cut short or with its markers destroyed --------------------
H, W = 2400, 3000
pic = photo(H, W, seed=4)
source = opened(put("pic.png", png_file(W, H, [], pixels=pic)))
whole_path = tmp("ours.jpg")
im.export_image(source, whole_path, fmt="jpeg", quality=95)        # restart markers every row of blocks
whole = opened(whole_path)
assert whole.how == "parallel JPEG", whole.how
data = open(whole_path, "rb").read()
middle = len(data) // 2
for label, blob in (("cut at 60%", data[:len(data) * 6 // 10]),
                    ("4000 random bytes", data[:middle] + np.random.default_rng(1).integers(0, 256, 4000, np.uint8)
                     .tobytes() + data[middle + 4000:])):
    store = load(put("damaged.jpg", blob))
    assert store.error is None and store.warning == im.DAMAGED_PART, (label, store.error, store.warning)
    same = (store.full == whole.full).all(axis=(1, 2))
    top = int(np.argmin(same))
    assert H // 4 < top < H, (label, top)        # the rows above the damage, as the whole file has them
    assert store.band_done.all() and pyramid_ok(store), label
print("JPEG with restart markers: cut short or markers destroyed, the top is shown with a warning")

# -- TIFF: strips that can't back the size the header claims ------------------------------
rows = np.random.default_rng(3).integers(1, 255, (96, 128, 3)).astype(np.uint8)
for comp in ("lzw", "zlib"):
    path = tmp(f"tall_{comp}.tif")
    tifffile.imwrite(path, rows, photometric="rgb", compression=comp)
    with tifffile.TiffFile(path, mode="r+") as tif:
        tif.pages[0].tags["ImageLength"].overwrite(300_000)
        tif.pages[0].tags["RowsPerStrip"].overwrite(300_000)
    store = load(path)
    # One strip for all the rows, which unpacks to 96 of them: the rest is missing, and said so.
    assert store.error is not None or store.warning == im.DAMAGED_PART, (comp, store.how, store.warning)
    path = tmp(f"long_{comp}.tif")
    tifffile.imwrite(path, rows, photometric="rgb", compression=comp)
    with tifffile.TiffFile(path, mode="r+") as tif:
        tif.pages[0].tags["ImageLength"].overwrite(3_000_000)
    # A strip listed for 96 rows where 3,000,000 need 31,250 of them: not opened at all.
    try:
        store = load(path)
        assert store.error is not None, (comp, store.how, store.warning)
    except formats.Damaged:
        pass
print("TIFF: strips missing for the size claimed refused; a strip that unpacks short warned of")

# -- 8-bit CIELab TIFF (libvips hands it over packed as LabQ) -------------------------------
yy, xx = np.mgrid[:64, :96]
rgb = np.dstack([xx * 255 // 95, yy * 255 // 63, np.full_like(xx, 60)]).astype(np.uint8)
vimg = pyvips.Image.new_from_memory(rgb.tobytes(), 96, 64, 3, "uchar").copy(interpretation="srgb")
for label, made in (("8-bit", vimg.colourspace("labq")), ("float", vimg.colourspace("lab"))):
    path = tmp(f"lab_{label}.tif")
    made.tiffsave(path)
    store = opened(path)
    error = np.abs(store.full.astype(int) - rgb)
    assert error.mean() < 2 and error.max() < 32, (label, error.mean(), error.max())
    assert store.bits == (8 if label == "8-bit" else 32), (label, store.bits)
print("CIELab TIFF at 8 bits and in floats: shown in its colours")

# -- TGA: 16-bit with an attribute bit claimed but left clear -------------------------------
TH, TW = 20, 30
words = np.random.default_rng(5).integers(0, 1 << 15, (TH, TW)).astype("<u2")


def tga16(pixels, descriptor):
    return struct.pack("<BBBHHBHHHHBB", 0, 0, 2, 0, 0, 0, 0, 0, TW, TH, 16, descriptor) + pixels.tobytes()


def shown(blob):
    return opened(put("t.tga", blob)).full.copy()


plain = shown(tga16(words, 0x20))                   # no alpha bits: the picture
assert plain.min() < 200
assert (shown(tga16(words, 0x21)) == plain).all()   # one claimed, all clear: the same picture, not a white page
cutout = words | np.where(np.arange(TW) < TW // 2, 0x8000, 0).astype("<u2")
half = shown(tga16(cutout, 0x21))                   # a real cutout: the clear half is transparent
assert (half[:, :TW // 2] == plain[:, :TW // 2]).all() and (half[:, TW // 2:] == 255).all()
print("TGA: an alpha bit left clear everywhere is no transparency; a real cutout still is")

# -- JPEG XR: pictures no wider than one block at low quality --------------------------------
narrow = opened(put("narrow.png", png_file(16, 40, [], pixels=photo(40, 16))))
for width in (1, 16):
    for quality in (1, 64):
        out = tmp(f"n{width}_{quality}.jxr")
        info = im.export_image(narrow, out, box=(width / 2, 20, width, 40), fmt="jxr", quality=quality)
        assert info["width"] == width and opened(out).width == width, (width, quality)
print("JPEG XR: 1 and 16 px wide pictures saved at quality 1 and 64")

# -- uncompressed TIFF: read with file reads, and let go before `done` -----------------------
big = photo(700, 900, seed=9)
for label, data_, kw in (("8-bit", big, {}), ("16-bit big-endian", big.astype(">u2") * 257, {"byteorder": ">"})):
    path = tmp(f"raw_{label[:2]}.tif")
    tifffile.imwrite(path, data_, photometric="rgb", **kw)
    store = opened(path)
    assert "uncompressed TIFF" in store.how and (store.full == big).all(), label
    assert can_delete(path), label                  # no handle or mapping left once loaded
cut = tmp("raw_cut.tif")
tifffile.imwrite(cut, big, photometric="rgb")
with open(cut, "r+b") as fh:
    fh.truncate(os.path.getsize(cut) - 5000)
raises(formats.Damaged, im.ImageStore.open, cut)
print("uncompressed TIFF: read without a mapping, the file let go; cut short is refused")

# -- this app's PNG: memory short for the parallel reader -> libvips --------------------------
own = tmp("own.png")
im.export_image(source, own, fmt="png")
assert opened(own).how == "parallel PNG"
real = formats.read_png_slab
calls = []


def short(view, info, slab, target):
    calls.append(slab)
    if slab == 3:
        raise MemoryError()
    return real(view, info, slab, target)


formats.read_png_slab = short
try:
    store = opened(own)
finally:
    formats.read_png_slab = real
assert calls and "libvips" in store.how and (store.full == pic).all() and store.warning is None, store.how
print("PNG written by this app: memory short for a slab, libvips reads it instead")

# -- the preview cache keeps the most recently used ------------------------------------------
cache = tmp("previews")
os.makedirs(cache)
saved = im.CACHE_DIR, im.PREVIEW_KEEP, im.PREVIEW_KEEP_BYTES
im.CACHE_DIR, im.PREVIEW_KEEP, im.PREVIEW_KEEP_BYTES = cache, 10, 1 << 30
try:
    now = time.time()
    names = [f"{i:040x}.jpg" for i in range(15)]
    for i, name in enumerate(names):
        with open(os.path.join(cache, name), "wb") as fh:
            fh.write(b"x" * 100)
        os.utime(os.path.join(cache, name), (now - 1000 + i, now - 1000 + i))     # names[14] newest
    for name, age in (("a" * 40 + ".jpg.part", 3600), ("b" * 40 + ".jpg.part", 5)):
        open(os.path.join(cache, name), "wb").close()
        os.utime(os.path.join(cache, name), (now - age, now - age))
    open(os.path.join(cache, "notes.txt"), "wb").close()
    im.prune_previews(keep=os.path.join(cache, names[0]))
    left = set(os.listdir(cache))
    assert left == set(names[5:]) | {names[0], "b" * 40 + ".jpg.part", "notes.txt"}, sorted(left)
    im.PREVIEW_KEEP_BYTES = 450      # and no more bytes than asked: the newest four of 100 bytes
    im.prune_previews()
    assert {n for n in os.listdir(cache) if n.endswith(".jpg")} == set(names[11:]), sorted(os.listdir(cache))
finally:
    im.CACHE_DIR, im.PREVIEW_KEEP, im.PREVIEW_KEEP_BYTES = saved
print("preview cache: least recently used, unfinished and over-size previews go; nothing else is touched")
print("ALL OK")
