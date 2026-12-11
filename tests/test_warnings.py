"""What the user is told about a file that is not all there. A damaged file is
shown as far as it can be read with ImageStore.warning saying so (never
silently, never as a small blurred stand-in); a file that can't be shown is
refused in plain words; a file is taken for what its contents are, not for
what it is called, and one that is nothing is not read to its end to find out."""
import gzip
import io
import struct
import zlib

import imagecodecs
from PIL import Image

from _util import formats, im, load, np, opened, photo, raises, tmp

H, W = 300, 400
pic = photo(H, W, seed=3)


def put(name, blob):
    path = tmp(name)
    with open(path, "wb") as fh:
        fh.write(bytes(blob))
    return path


def encoded(fmt, picture=pic, **kw):
    blob = io.BytesIO()
    Image.fromarray(picture).save(blob, fmt, **kw)
    return blob.getvalue()


def rows_right(store, want=pic, slack=40):
    """How many rows of the picture came out as they should."""
    return int((np.abs(store.full.astype(int) - want).max(axis=(1, 2)) <= slack).sum())


def cut(blob, part=0.6):
    return blob[:int(len(blob) * part)]


# -- whole files say nothing ------------------------------------------------------------
png, jpg, gif = encoded("PNG"), encoded("JPEG", quality=92), encoded("GIF")
jxr, qoi, pcx = imagecodecs.jpegxr_encode(pic, level=0.9), imagecodecs.qoi_encode(pic), encoded("PCX")
whole = {}
for name, blob in (("whole.png", png), ("whole.jpg", jpg), ("whole.gif", gif), ("whole.webp", encoded("WEBP")),
                   ("whole.tif", encoded("TIFF")), ("whole.jxr", jxr), ("whole.qoi", qoi), ("whole.pcx", pcx),
                   ("whole.bmp", encoded("BMP"))):
    store = opened(put(name, blob))
    assert store.warning is None and (store.width, store.height) == (W, H), (name, store.warning)
    whole[name[6:]] = store.full.copy()
print("whole files: no warning")

# -- a file cut short: shown as far as it goes, with a warning -----------------------------
for name, blob in (("cut.png", png), ("cut.jpg", jpg), ("cut.gif", gif)):
    store = opened(put(name, cut(blob)))
    assert store.warning == im.DAMAGED_PART, (name, store.warning)
    # (A PNG is read by dfv_core.dll when it is there; the rest, and PNGs without it, by libvips.)
    assert (store.width, store.height) == (W, H) and ("libvips" in store.how or "dfv_core" in store.how), (name, store.how)
    assert 100 < rows_right(store, whole[name[4:]], 2) < H, (name, rows_right(store))   # sharp, down to the damage
for name, blob in (("cut.jxr", jxr), ("cut.qoi", qoi), ("cut.pcx", pcx)):
    store = opened(put(name, cut(blob)))
    assert store.warning == formats.INCOMPLETE, (name, store.warning)
    assert 100 < rows_right(store, whole[name[4:]], 2) < H, (name, rows_right(store))
for message in (im.DAMAGED_PART, formats.INCOMPLETE):
    assert "fresh copy" in message and "\n" not in message and len(message) < 140       # fits a status line
print("PNG, JPEG, GIF, JPEG XR, QOI and PCX cut short: the part that is there, and a warning")

# The same through every way up a JPEG can be stored (turned ones are read in bands too).
for turn in (1, 3, 6, 8):
    exif = Image.Exif()
    exif[0x0112] = turn
    blob = encoded("JPEG", quality=92, exif=exif)
    store = opened(put("turned.jpg", blob))
    assert store.warning is None and (store.width, store.height) == ((W, H) if turn < 5 else (H, W)), turn
    whole = store.full.copy()
    store = opened(put("turned_cut.jpg", cut(blob)))
    assert store.warning == im.DAMAGED_PART and store.full.shape == whole.shape, (turn, store.warning)
    same = (np.abs(store.full.astype(int) - whole).max(axis=2) <= 2).mean()
    assert 0.3 < same < 0.95, (turn, same)                   # the part before the cut is there, the rest is not
print("JPEG stored turned: upright, and a cut one still shown in part with the warning")

# Damage libvips stops at but another reader gets through: the whole picture, and a word about it.
at = png.index(b"IDAT")
(size,) = struct.unpack(">I", png[at - 4:at])
bad = bytearray(png)
bad[at + 4 + size] ^= 0xFF                                   # the checksum of the pixel data
store = opened(put("checksum.png", bad))
assert rows_right(store, slack=0) == H and store.warning and "slightly damaged" in store.warning, store.warning
assert "whole picture" in store.warning and "\n" not in store.warning
print("PNG with a bad checksum: whole picture, warning that the file is slightly damaged")

# A saved copy of a damaged picture is the part that was shown.
store = opened(put("cut.jpg", cut(jpg)))
info = im.export_image(store, tmp("saved.png"), fmt="png")
assert info["from_ram"] and (opened(info["path"]).full == store.full).all()
wide = photo(1024, 1536, seed=4)
path = put("wide_cut.jpg", cut(encoded("JPEG", picture=wide, quality=92)))
store = opened(path, workers=4, ram=3 << 20)                 # too little memory for full size: saving reads the file
assert store.warning == im.DAMAGED_PART and store.top >= 1, (store.warning, store.top)
info = im.export_image(store, tmp("streamed.png"), fmt="png")
assert not info["from_ram"]
saved = opened(info["path"])
assert (saved.width, saved.height) == (1536, 1024) and 300 < rows_right(saved, wide) < 1024
print("saving a damaged picture: what was shown is what is written, from memory or from the file")

# -- files that can't be what they say ------------------------------------------------------
liar = bytearray(png)
liar[16:24] = struct.pack(">II", 20000, 20000)
liar[29:33] = struct.pack(">I", zlib.crc32(bytes(liar[12:29])))
error = raises(formats.Damaged, im.ImageStore.open, put("liar.png", liar))
assert "20,000 x 20,000" in str(error) and "fresh copy" in str(error), str(error)
for name, blob in (("stub.pcx", pcx[:128]), ("stub2.pcx", pcx[:300])):
    error = raises(formats.Damaged, im.ImageStore.open, put(name, blob))
    assert "incomplete" in str(error) and "400 x 300" in str(error), str(error)
print("a PNG or PCX far too small for the picture its header claims: refused as damaged")

big = photo(1200, 1600, seed=3)                              # big enough to be written in several slabs
formats.write_png(tmp("own.png"), big, threads=4)
assert opened(tmp("own.png")).how == "parallel PNG"
blob = bytearray(open(tmp("own.png"), "rb").read())
for i in range(len(blob) // 2, len(blob) // 2 + 64):
    blob[i] ^= 0x5A
store = load(put("own_spoiled.png", blob))
assert isinstance(store.error, formats.Damaged), repr(store.error)
text = str(store.error)
assert "Part of this PNG file is damaged" in text and "row" in text and "fresh copy" in text, text
assert "zlib" not in text.split("\n")[0] and "Error -3" not in text.split("\n")[0], text
print("this viewer's own PNG with spoiled bytes: the error says which rows, in plain words")

# -- 12-bit JPEG: read (by another library), and still told when it is cut --------------------
deep = (pic.astype(np.uint16) << 4) | (pic >> 4)
blob = imagecodecs.jpeg_encode(deep, level=95, bitspersample=12)
store = opened(put("deep.jpg", blob))
assert store.bits == 12 and store.warning is None and "imagecodecs" in store.how, (store.bits, store.warning, store.how)
assert np.abs(store.full.astype(int) - pic).mean() < 4
store = opened(put("deep_cut.jpg", cut(blob)))
assert store.warning == formats.INCOMPLETE and 100 < rows_right(store) < H, (store.warning, rows_right(store))
print("12-bit JPEG: opens with its depth reported; a cut one carries the warning")

# -- what a file is comes from its contents ---------------------------------------------------
light = (pic / 255.0).astype(np.float32)
for name, blob, how in (
        ("exr_named.png", imagecodecs.exr_encode(light), "OpenEXR"),
        ("hdr_named.jpg", imagecodecs.rgbe_encode(light), "Radiance HDR"),
        ("png_named.jpg", png, "PNG"), ("jpg_named.png", jpg, "JPEG"), ("png_named.tif", png, "PNG"),
        ("tif_named.png", encoded("TIFF"), "TIFF"), ("qoi_named.bmp", qoi, "QOI"), ("jxr_named.tif", jxr, "JPEG XR"),
        ("gif_named.webp", gif, "GIF"), ("bmp_named.tga", encoded("BMP"), "BMP"), ("no_extension", jxr, "JPEG XR")):
    store = opened(put(name, blob))
    assert (store.width, store.height) == (W, H) and (how in store.how or how == "TIFF"), (name, store.how)
    assert store.warning is None, (name, store.warning)
for head, ext, kind in ((b"\x89PNG\r\n\x1a\n", ".jpg", "png"), (b"\xff\xd8\xff\xe0", ".png", "jpeg"),
                        (b"II*\0", ".png", "tiff"), (b"II*\0", ".nef", "raw"), (b"8BPS\0\1", "", "psd"),
                        (b"8BPS\0\2", ".psd", "psd"), (b"\x76\x2f\x31\x01", ".hdr", "exr"), (b"qoif", ".x", "qoi"),
                        (b"#?RADIANCE\n", ".exr", "rgbe"), (b"P7\nWIDTH 2\n", ".pnm", "pam"), (b"Pf\n1 1\n", "", "pfm"),
                        (b"\0\0\0\x1cftypavif\0\0\0\0avifmif1", ".heic", "avif"),
                        (b"\0\0\0\x1cftypheic\0\0\0\0mif1heic", ".avif", "heif"),
                        (b"\0\0\0\x18ftypcrx \0\0\0\1crx isom", ".cr3", "raw"),
                        (b"\0\0\1\0\1\0" + b"\x20\x20" + b"\0" * 10 + b"\x16\0\0\0", ".ico", "ico"),
                        (b"\0\0\2\0\1\0" + b"\x20\x20" + b"\0" * 10 + b"\x16\0\0\0", ".ico", "cur"),
                        (b"\0\0\1\0\1\0", ".ico", None),      # a list of pictures that points nowhere
                        (b"\0" * 64, ".jpg", None), (b"", ".png", None), (b"hello, this is a text file\n", ".tga", None)):
    assert formats.sniff(head + b"\0" * 40, ext) == kind, (head, ext, formats.sniff(head + b"\0" * 40, ext))
print("contents beat the name: every sample opens as what it is, under any extension or none")

# Nothing recognisable inside: refused from the first few kB, never read whole.
slurped = []
real_slurp = formats._slurp
formats._slurp = lambda path, *a, **kw: (slurped.append(path), real_slurp(path, *a, **kw))[1]
junk = np.random.default_rng(1).integers(0, 256, 3 << 20, dtype=np.uint8).tobytes()
junk = b"\x55\xaa" + junk                                    # (no chance of a real signature at the start)
for ext in (".jxr", ".exr", ".hdr", ".jp2", ".jxl", ".psd", ".tga", ".qoi", ".dds", ".pcx", ".ico", ".jpg", ".png",
            ".avif", ".heic", ".bmp", ".pfm", ".cr2", ".nef", ".dng", ".svg", ""):
    error = raises(formats.Unreadable, im.ImageStore.open, put("junk" + ext, junk))
    text = str(error)
    assert "isn't a picture" in text and "Store" not in text and "0x" not in text and tmp("") not in text, (ext, text)
# (Only a camera's name gets a file as far as Windows' codecs: RAW formats are too many to know by sight.)
assert all(path.endswith((".cr2", ".nef", ".dng")) for path in slurped), slurped
formats._slurp = real_slurp
assert formats.identify(put("junk.cr2", junk)) == "raw?" and formats.RAW_MAX <= 1 << 30     # and never a huge one
error = raises(formats.Damaged, im.ImageStore.open, put("empty.png", b""))
assert "empty" in str(error)
print("3 MB of noise under 22 names: refused as no picture, without reading the file in")

# -- errors in plain words ---------------------------------------------------------------------
said = formats.plain(RuntimeError("IWICBitmapDecoder failed (HRESULT 0x88982F50)"))
assert said == "Windows has no codec installed for this kind of file", said
said = formats.plain(RuntimeError("CreateDecoderFromStream failed (HRESULT 0xC00D5212)"))
assert "HEVC" in said and "0x" not in said, said
said = formats.plain(RuntimeError("Something failed (HRESULT 0x81234567)"))
assert "could not decode" in said and "0x81234567" in said, said       # unknown: in words, number kept for a search
where = "C:\\Users\\someone\\Pictures\\a very long folder name\\holiday.png"
said = formats.plain(OSError(f"cannot identify image file '{where}'"), where)
assert "someone" not in said and "identify" in said, said
assert formats.plain(MemoryError()) == "not enough memory"
assert len(formats.plain(ValueError("x " * 5000))) < 320
error = formats.Unreadable("This file can't be opened.", ["Pillow: no", "libvips: no"])
assert str(error).startswith("This file can't be opened.") and str(error).endswith("  Pillow: no\n  libvips: no")
webp = encoded("WEBP", lossless=True)
path = put("cut.webp", cut(webp))
error = raises(formats.Unreadable, im.ImageStore.open, path)
first, rest = str(error).split("\n", 1)
assert first.startswith("This WebP file can't be opened") and "saving it again" in first, first
assert "libvips:" in rest and "Pillow:" in rest and path not in str(error) and "cut.webp" not in rest, rest
store = load(put("cut.avif", cut(imagecodecs.avif_encode(pic, level=90))))
text = str(store.error)
assert isinstance(store.error, ValueError) and "damaged or incomplete" in text.split("\n")[0], text
assert "(2." not in text and tmp("") not in text, text         # no bare error numbers, no path
print("errors: the reason first in plain words, the readers' own words after, no paths, no Windows error codes")

# -- HEIC photos through Windows' codecs ---------------------------------------------------------
try:
    heic = imagecodecs.wic_encode(pic, level=0.9, format="heif")
    imagecodecs.wic_decode(heic)
except Exception as exc:
    print(f"HEIC: skipped, Windows can't write or read it here ({formats.plain(exc)})")
else:
    for name in ("photo.heic", "photo.heif", "photo.jpg"):
        store = opened(put(name, heic))
        assert "Windows codecs" in store.how and (store.width, store.height) == (W, H), (name, store.how)
        error = np.abs(store.full.astype(int) - pic).mean()
        assert error < 8 and store.warning is None, (name, error, store.warning)
    error = raises(formats.Unreadable, im.ImageStore.open, put("cut.heic", cut(heic)))
    first = str(error).split("\n")[0]
    assert "HEIC" in first and ("fresh copy" in first or "Microsoft Store" in first), first
    assert "0x" not in str(error) and "HRESULT" not in str(error), str(error)
    print("HEIC: opened by Windows' codecs under any name; a cut one is refused with what to do")

# -- saving: the sizes JPEG and PDF can hold -------------------------------------------------------
for key in ("jpeg", "pdf"):
    im.check_size(formats.SAVE[key], 65500, 10)
    error = raises(ValueError, im.check_size, formats.SAVE[key], 10, 65501)
    assert "65,500" in str(error) and "TIFF or PNG" in str(error), str(error)
for key in ("png", "tiff"):
    im.check_size(formats.SAVE[key], 70000, 70000)
print("JPEG and PDF refuse 65,501 px before any work is done; PNG and TIFF don't")

# -- SVG ---------------------------------------------------------------------------------------------
SVG = b'<svg xmlns="http://www.w3.org/2000/svg" %s><rect x="10" y="10" width="20" height="20" fill="#f00"/></svg>'


def drawn(name, attrs, before=b""):
    store = opened(put(name, before + SVG % attrs))
    return store, round(store.ppi / 96)


store, times = drawn("long.svg", b'width="64" height="64"',
                     b'<?xml version="1.0" encoding="UTF-8"?>\n<!-- ' + b"licence text " * 800 + b"-->\n<!DOCTYPE svg>\n")
assert store.width == 64 * times and times > 1 and "SVG" in store.how        # found past 10 kB of preamble
assert store.full[20 * times, 20 * times].tolist() == [255, 0, 0] and store.full[2, 2].tolist() == list(formats.PAGE)
store, times = drawn("mm.svg", b'width="50mm" height="30mm" viewBox="0 0 50 30"')
assert abs(store.width / times - 50 / 25.4 * 96) < 1 and abs(store.height / times - 30 / 25.4 * 96) < 1   # 96 px an inch
assert max(store.width, store.height) >= 3900 and store.ppi == 96.0 * times  # sharp, and it still measures 50 mm
assert abs(store.width / store.ppi * 25.4 - 50) < 0.3
store, times = drawn("icon.svg", b'viewBox="0 0 40 40"')
assert times == 100 and (store.width, store.height) == (4000, 4000)
edge = store.full[1000 - 3:1000 + 3, 2000, 1]                                # the square's top edge: one sharp step
assert edge[0] == 255 and edge[-1] == 0, edge.tolist()
store, times = drawn("unsized.svg", b"")                                     # no size, no viewBox: nothing to scale by
assert times == 1 and max(store.width, store.height) < 200, (store.width, store.height)
store, times = drawn("huge.svg", b'width="6000" height="3000" viewBox="0 0 40 20"')
assert times == 1 and (store.width, store.height) == (6000, 3000)            # big already: drawn as it asks
store = opened(put("packed.svgz", gzip.compress(SVG % b'width="64" height="64"')))
assert "SVG" in store.how and store.full[20 * store.width // 64, 20 * store.width // 64].tolist() == [255, 0, 0]
print("SVG: found after a long preamble, millimetres at 96 px an inch, small drawings made sharp, .svgz")
print("ALL OK")
