"""The readers in formats.py for files that are decoded whole: what a fourth
channel is comes from the file's header and never from the array's shape;
Photoshop files at every depth; OpenEXR channels by name; Radiance HDR rows
the right way up; PFM, PGM and PAM as stored; icons and cursors at their best
size and depth; AVIF upright at every depth; floats and 16-bit samples
converted by lookup, on threads, with the exact sRGB curve."""
import io
import struct

import imagecodecs
import tifffile
from PIL import Image

from _util import formats, im, np, opened, photo, raises, tmp

H, W = 40, 60
pic = photo(H, W, seed=5)
PAGE = np.array(formats.PAGE)


def put(name, blob):
    path = tmp(name)
    with open(path, "wb") as fh:
        fh.write(bytes(blob))
    return path


def shown(path):
    return opened(path).full.astype(int)


def curve(linear):
    """Linear light 0..1 as the bytes a screen is sent (the sRGB curve, to the nearest)."""
    return np.floor(formats.srgb_curve(np.clip(linear, 0, 1)) * 255 + 0.5).astype(int)


def on_page(colour, alpha):
    """8-bit colour under 8-bit alpha, laid on the page."""
    alpha = alpha.astype(int)[:, :, None]
    return (colour.astype(int) * alpha + PAGE * (255 - alpha) + 127) // 255


def worst(got, want):
    return int(np.abs(np.asarray(got, int) - np.asarray(want, int)).max())


# -- to_rgb8: lookup tables, bands, threads ---------------------------------------
rng = np.random.default_rng(7)
values = np.concatenate([rng.uniform(-0.2, 1.3, 5000), [0, 1, 0.0031308, 0.5, np.nan, np.inf, -np.inf, 1e-9, 0.2140]])
values = np.resize(values, (60, 90, 3))
exact = np.nan_to_num(values, nan=0.0, posinf=1.0, neginf=0.0)
for dtype, slack in ((np.float32, 1), (np.float16, 0)):
    arr = values.astype(dtype)
    out, bits = formats.to_rgb8(arr)
    assert bits == dtype().itemsize * 8 and out.dtype == np.uint8 and out.shape == (60, 90, 3)
    # (a half-float is converted from its own value exactly; a float32 by 65,536 steps: within a level)
    assert worst(out, curve(np.nan_to_num(arr.astype(np.float64), nan=0.0, posinf=1.0, neginf=0.0))) <= slack, dtype
    assert worst(out, curve(exact)) <= 1
    assert (formats.to_rgb8(arr, threads=6)[0] == out).all()
    shown_as_is = formats.to_rgb8(arr, linear=False)[0]                # already display values: only scaled
    assert worst(shown_as_is, np.floor(np.clip(exact.astype(dtype), 0, 1).astype(np.float64) * 255 + 0.5)) <= 1
assert formats.to_rgb8(np.full((1, 1), 0.5, np.float32))[0][0, 0, 0] == 188      # not the 186 of a 2.2 power
big = rng.uniform(0, 1, (700, 900, 4)).astype(np.float32)                         # enough rows for several bands
one, many = formats.to_rgb8(big, threads=1)[0], formats.to_rgb8(big, threads=8)[0]
assert (one == many).all() and worst(one, (curve(big[:, :, :3]) * np.floor(big[:, :, 3:] * 255 + 0.5)
                                           + PAGE * (255 - np.floor(big[:, :, 3:] * 255 + 0.5)) + 127) // 255) <= 2
wide = rng.integers(0, 65536, (700, 900, 3)).astype(np.uint16)
assert (formats.to_rgb8(wide, threads=8)[0] == wide >> 8).all()
linear16, bits = formats.to_rgb8(wide, linear=True, threads=8)
assert bits == 16 and worst(linear16, curve(wide / 65535)) == 0
ready = np.ascontiguousarray(pic)
assert formats.to_rgb8(ready)[0] is ready                                       # 8-bit RGB: not copied
flags = np.zeros((4, 6), bool)
flags[:, 3:] = True
assert formats.to_rgb8(flags.view(np.uint8).__mul__(255).view(bool))[0][0, :, 0].tolist() == [0, 0, 0, 255, 255, 255]
assert formats.to_rgb8(np.array([[0, 1 << 21, (1 << 22) - 1, 1 << 30]], np.uint32), 22)[0][0, :, 0].tolist() == [
    0, 128, 255, 255]
print("to_rgb8: exact sRGB curve by lookup for float16 and float32, same on one thread or many, no copy of 8-bit RGB")

# -- deep whole numbers -------------------------------------------------------------
ramp22 = (np.tile(np.arange(W), (H, 1)).astype(np.uint32) * ((1 << 22) - 1) // (W - 1))
store = opened(put("deep.jp2", imagecodecs.jpeg2k_encode(ramp22, codecformat="jp2", reversible=True, bitspersample=22)))
assert store.bits == 22 and store.grey and worst(store.full[:, :, 0], ramp22 >> 14) == 0, store.bits
print("22-bit JPEG 2000 held in 32-bit numbers: full range, real depth reported")

# -- a fourth channel is what the file says it is -------------------------------------
zero = np.zeros((H, W), np.uint8)
tga = struct.pack("<BBBHHBHHHHBB", 0, 0, 2, 0, 0, 0, 0, 0, W, H, 32, 0x20) + np.dstack([pic[:, :, ::-1], zero]).tobytes()
assert worst(shown(put("alpha0.tga", tga)), pic) == 0                           # 32 bits, "0 alpha bits": opaque
half = np.full((H, W), 128, np.uint8)
tga = struct.pack("<BBBHHBHHHHBB", 0, 0, 2, 0, 0, 0, 0, 0, W, H, 32, 0x28) + np.dstack([pic[:, :, ::-1], half]).tobytes()
assert worst(shown(put("alpha8.tga", tga)), on_page(pic, half)) <= 1            # 8 alpha bits: transparency
inks = np.dstack([255 - pic, zero])                                             # no black ink: paper = the picture
assert worst(shown(put("cmyk.jxr", imagecodecs.jpegxr_encode(inks, photometric="CMYK"))), pic) <= 1
blob = io.BytesIO()
Image.fromarray(inks, "CMYK").save(blob, "JPEG2000", irreversible=False)
assert worst(shown(put("cmyk.jp2", blob.getvalue())), pic) <= 1
other = np.full((H, W), 90, np.uint8)                                            # a fourth band that is not alpha
for extra, want in (("unspecified", pic), ("unassalpha", on_page(pic, other))):
    blob = imagecodecs.jpeg2k_encode(np.dstack([pic, other]), codecformat="jp2", reversible=True, extrasample=extra)
    assert worst(shown(put("four.jp2", blob)), want) <= 1, extra
blob = imagecodecs.jpeg2k_encode(np.dstack([pic, other]), codecformat="j2k", reversible=True)
assert worst(shown(put("four.j2k", blob)), on_page(pic, other)) <= 1            # a bare codestream: taken for alpha
assert worst(shown(put("four.jxr", imagecodecs.jpegxr_encode(np.dstack([pic, other])))), on_page(pic, other)) <= 1
assert worst(shown(put("four.jls", imagecodecs.jpegls_encode(np.dstack([pic, other])))), pic) == 0
store = opened(put("grey_extra.jxl", imagecodecs.jpegxl_encode(
    np.stack([pic[:, :, 0], other, zero]), lossless=True, planar=True, photometric="GRAY")))   # two spare channels
assert store.grey and worst(store.full[:, :, 0], pic[:, :, 0]) == 0 and worst(store.full[:, :, 2], pic[:, :, 0]) == 0
print("TGA, JPEG 2000, JPEG XR, JPEG-LS and JPEG XL: transparency only where the header says so, CMYK as colour")


# -- Photoshop -----------------------------------------------------------------------
def psd(planes, depth, mode, version=1, packed=False, layers=None, resources=b""):
    """A Photoshop file from (channels, rows, columns) planes, written to Adobe's
    description of the format. layers: the layer count to put in the layer section."""
    count, rows, columns = planes.shape
    wide = ">I" if version == 1 else ">Q"
    section = b"" if layers is None else struct.pack(wide, 2) + struct.pack(">h", layers)
    kind = {8: "u1", 16: ">u2", 32: ">f4"}[depth]
    out = (b"8BPS" + struct.pack(">H6xHIIHH", version, count, rows, columns, depth, mode) + struct.pack(">I", 0)
           + struct.pack(">I", len(resources)) + resources + struct.pack(wide, len(section)) + section)
    if not packed:
        return out + struct.pack(">H", 0) + planes.astype(kind).tobytes()
    lines = [imagecodecs.packbits_encode(planes[c, y].astype(kind).tobytes()) for c in range(count) for y in range(rows)]
    sizes = np.array([len(line) for line in lines], ">u2" if version == 1 else ">u4")
    return out + struct.pack(">H", 1) + sizes.tobytes() + b"".join(lines)


planes = np.moveaxis(pic, 2, 0)
planes16 = planes.astype(np.uint16) * 257
for label, blob, want, bits in (
        ("RGB 8 packed", psd(planes, 8, 3, packed=True), pic, 8),
        ("RGB 16", psd(planes16, 16, 3), pic, 16),
        ("RGB 16 packed", psd(planes16, 16, 3, packed=True), pic, 16),
        ("RGB 16 large document", psd(planes16, 16, 3, version=2, packed=True), pic, 16),
        ("RGB 32-bit float", psd((planes / 255).astype(np.float32), 32, 3), curve(pic / 255), 32),
        ("grey 16", psd(planes16[:1], 16, 1), np.dstack([pic[:, :, 0]] * 3), 16),
        ("Lab: lightness in grey", psd(planes, 8, 9), np.dstack([pic[:, :, 0]] * 3), 8),
        ("CMYK", psd(np.concatenate([planes, np.full((1, H, W), 255, np.uint8)]), 8, 4), pic, 8),
        ("CMYK 16 with black", psd(np.concatenate([planes16, np.full((1, H, W), 32896, np.uint16)]), 16, 4),
         (pic.astype(int) * 128 + 127) // 255, 16),
        ("a saved selection is not transparency", psd(np.concatenate([planes, half[None]]), 8, 3), pic, 8),
        # Photoshop stores the merged picture laid on white already: shown as stored ...
        ("transparency of the merged picture", psd(np.concatenate([np.moveaxis(on_page(pic, half), 2, 0).astype(np.uint8),
                                                                   half[None]]), 8, 3, layers=-1), on_page(pic, half), 8),
        ("... at 16 bits too", psd(np.concatenate([np.moveaxis(on_page(pic, half), 2, 0).astype(np.uint16) * 257,
                                                   half[None].astype(np.uint16) * 257]), 16, 3, layers=-1),
         on_page(pic, half), 16),
        # ... and colour another writer left under alpha 0 is not shown.
        ("colour under no coverage", psd(np.concatenate([planes, zero[None]]), 8, 3, layers=-1),
         np.full_like(pic, 255), 8)):
    for name in ("sample.psd", "sample.psb"):
        store = opened(put(name, blob))
        assert "Photoshop" in store.how and "Pillow" not in store.how, (label, store.how)
        assert store.bits == bits and worst(store.full, want) <= 1, (label, name, store.bits, worst(store.full, want))
profile = im.srgb_profile_bytes()
resource = b"8BIM" + struct.pack(">H", 1039) + b"\0\0" + struct.pack(">I", len(profile)) + profile + b"\0" * (len(profile) & 1)
assert opened(put("tagged.psd", psd(planes16, 16, 3, resources=resource))).icc == profile
store = opened(put("indexed.psd", psd(planes[:1], 8, 1)[:24] + struct.pack(">H", 2) + struct.pack(">I", 768)
                   + bytes(range(256)) * 3 + struct.pack(">II", 0, 0) + struct.pack(">H", 0) + planes[0].tobytes()))
assert "Pillow" in store.how and worst(store.full[:, :, 1], pic[:, :, 0]) == 0   # other colour modes: left to Pillow
error = raises(formats.Damaged, im.ImageStore.open, put("cut.psd", psd(planes16, 16, 3)[:-500]))
assert "incomplete" in str(error) and "Photoshop" in str(error), str(error)
print("Photoshop: 8, 16 and 32 bits, packed or not, PSD and PSB, grey, Lab, CMYK; a cut-off file is called incomplete")


# -- OpenEXR: channels by name ---------------------------------------------------------
def exr(channels):
    """An uncompressed scanline EXR from {name: (rows, columns) float32 plane}."""
    names = sorted(channels)                                   # the format stores channels alphabetically
    rows, columns = channels[names[0]].shape
    chlist = b"".join(name.encode() + b"\0" + struct.pack("<iB3xii", 2, 0, 1, 1) for name in names) + b"\0"
    box = struct.pack("<4i", 0, 0, columns - 1, rows - 1)

    def attr(name, kind, value):
        return name.encode() + b"\0" + kind.encode() + b"\0" + struct.pack("<i", len(value)) + value
    head = (struct.pack("<II", 20000630, 2) + attr("channels", "chlist", chlist) + attr("compression", "compression", b"\0")
            + attr("dataWindow", "box2i", box) + attr("displayWindow", "box2i", box) + attr("lineOrder", "lineOrder", b"\0")
            + attr("pixelAspectRatio", "float", struct.pack("<f", 1.0))
            + attr("screenWindowCenter", "v2f", struct.pack("<ff", 0, 0))
            + attr("screenWindowWidth", "float", struct.pack("<f", 1.0)) + b"\0")
    lines = []
    for y in range(rows):
        body = b"".join(channels[name][y].astype("<f4").tobytes() for name in names)
        lines.append(struct.pack("<ii", y, len(body)) + body)
    table, at = b"", len(head) + 8 * rows
    for line in lines:
        table += struct.pack("<Q", at)
        at += len(line)
    return head + table + b"".join(lines)


light = (pic / 255.0).astype(np.float32)
r, g, b = light[:, :, 0], light[:, :, 1], light[:, :, 2]
depth, clear = np.full_like(r, 0.3), np.full_like(r, 128 / 255)
want = curve(light)
# OpenEXR's colour is premultiplied by its alpha, and the white page shows through in
# light: what is shown is the curve of (colour + (1 - alpha) x white).
seen = curve(light * clear[:, :, None] + (1 - clear[:, :, None]))
for label, channels, expected in (
        ("R G B", {"R": r, "G": g, "B": b}, want),
        ("R G B A", {"R": r * clear, "G": g * clear, "B": b * clear, "A": clear}, seen),
        ("R G B and depth", {"R": r, "G": g, "B": b, "Z": depth}, want),
        ("a named layer", {"diffuse.R": r, "diffuse.G": g, "diffuse.B": b}, want),
        ("Blender's layers", {"ViewLayer.Combined.R": r * clear, "ViewLayer.Combined.G": g * clear,
                              "ViewLayer.Combined.B": b * clear, "ViewLayer.Combined.A": clear,
                              "ViewLayer.Depth.Z": depth}, seen),
        ("a soft white edge on the white page", {"R": clear, "G": clear, "B": clear, "A": clear},
         np.full_like(pic, 255)),
        ("colour beside other passes", {"R": r, "G": g, "B": b, "normal.X": depth, "normal.Y": depth, "normal.Z": depth,
                                        "id": depth}, want),
        ("luminance", {"Y": g, "Z": depth}, np.dstack([curve(g)] * 3)),
        ("depth alone", {"Z": g}, np.dstack([curve(g)] * 3))):
    assert worst(shown(put("named.exr", exr(channels))), expected) <= 1, label
print("OpenEXR: red, green, blue and alpha found by name, in layers too; depth and other passes left out")

# -- Radiance HDR: every scan order ---------------------------------------------------
# One byte of mantissa per colour and a shared exponent; 128 makes the value mantissa / 256.
small = pic[:6, :5]
rgbe = np.dstack([small, np.full(small.shape[:2], 128, np.uint8)])
turned = np.moveaxis(rgbe, 0, 1)                 # column by column


def hdr(resolution, stored):
    return put("order.hdr", b"#?RADIANCE\nFORMAT=32-bit_rle_rgbe\n\n" + resolution.encode() + b"\n" + stored.tobytes())


usual = shown(hdr("-Y 6 +X 5", rgbe))
assert usual.shape == (6, 5, 3) and worst(usual, curve(small / 256)) <= 1
# Y counts upwards and X to the right; the sign says which way the file runs, and
# the axis named first is the one a scanline steps along.
for resolution, stored in (("+Y 6 +X 5", rgbe[::-1]), ("-Y 6 -X 5", rgbe[:, ::-1]), ("+Y 6 -X 5", rgbe[::-1, ::-1]),
                           ("+X 5 -Y 6", turned), ("+X 5 +Y 6", turned[:, ::-1]),
                           ("-X 5 -Y 6", turned[::-1]), ("-X 5 +Y 6", turned[::-1, ::-1])):
    got = shown(hdr(resolution, stored))
    assert got.shape == usual.shape and (got == usual).all(), resolution
store = opened(put("plain.hdr", b"FORMAT=32-bit_rle_rgbe\n\n-Y 6 +X 5\n" + rgbe.tobytes()))     # no "#?" line
assert (store.full == usual).all()
print("Radiance HDR: all eight scan orders come out the right way up")

# -- PFM, PGM, PAM ---------------------------------------------------------------------
for order, scale in (("<", b"-1.0"), (">", b"1.0")):
    blob = b"PF\n%d %d\n%s\n" % (W, H, scale) + light[::-1].astype(order + "f4").tobytes()
    store = opened(put("colour.pfm", blob))
    assert store.bits == 32 and not store.grey and worst(store.full, want) == 0, order
    blob = b"Pf\n%d %d\n%s\n" % (W, H, scale) + g[::-1].astype(order + "f4").tobytes()
    store = opened(put("grey.pfm", blob))
    assert store.grey and worst(store.full[:, :, 0], curve(g)) == 0, order
assert shown(put("one.pfm", b"Pf\n1 1\n-1.0\n" + struct.pack("<f", 0.5)))[0, 0].tolist() == [188] * 3
error = raises(formats.Damaged, im.ImageStore.open, put("cut.pfm", blob[:-100]))
assert "incomplete" in str(error)
mid = (20000 + np.arange(H * W).reshape(H, W) * 4).astype(np.uint16)             # 20000..29596: a dim, flat picture
store = opened(put("mid.pgm", b"P5\n%d %d\n65535\n" % (W, H) + mid.astype(">u2").tobytes()))
assert store.bits == 16 and worst(store.full[:, :, 0], mid >> 8) == 0            # as stored, not stretched to 0..255
for tupl, data, expected in (
        (b"RGB", pic, pic), (b"RGB_ALPHA", np.dstack([pic, half]), on_page(pic, half)),
        (b"GRAYSCALE", pic[:, :, :1], np.dstack([pic[:, :, 0]] * 3)),
        (b"GRAYSCALE_ALPHA", np.dstack([pic[:, :, 0], half]), on_page(np.dstack([pic[:, :, 0]] * 3), half)),
        (b"BLACKANDWHITE", (pic[:, :, :1] > 127).astype(np.uint8), np.dstack([(pic[:, :, 0] > 127) * 255] * 3))):
    most = 1 if tupl == b"BLACKANDWHITE" else 255
    head = b"P7\n# made by the test\nWIDTH %d\nHEIGHT %d\nDEPTH %d\nMAXVAL %d\nTUPLTYPE %s\nENDHDR\n" % (
        W, H, data.shape[2], most, tupl)
    for name in ("sample.pam", "sample.pnm"):
        assert worst(shown(put(name, head + data.tobytes())), expected) <= 1, (tupl, name)
head = b"P7\nWIDTH %d\nHEIGHT %d\nDEPTH 1\nMAXVAL 65535\nTUPLTYPE GRAYSCALE\nENDHDR\n" % (W, H)
store = opened(put("deep.pam", head + mid.astype(">u2").tobytes()))
assert store.bits == 16 and worst(store.full[:, :, 0], mid >> 8) == 0
print("PFM colour and grey in both byte orders, 16-bit PGM unstretched, PAM with and without transparency")


# -- icons and cursors -------------------------------------------------------------------
def icon_entry(size, depth, pixels, alpha=None):
    """One picture of an icon file in its classic form: a header, the pixels bottom
    row first (BGRA, or 4 bits through a grey palette), then a one-bit mask."""
    head = struct.pack("<IiiHHIIiiII", 40, size, size * 2, 1, depth, 0, 0, 0, 0, 0, 0)
    mask = bytes(size * (-(-size // 32) * 4))
    if depth == 32:
        body = np.dstack([pixels[:, :, ::-1], alpha])[::-1].tobytes()
        return head + body + mask
    palette = b"".join(bytes([v * 17, v * 17, v * 17, 0]) for v in range(16))
    nibbles = (pixels[:, :, 0] >> 4)[::-1]
    return head + palette + ((nibbles[:, 0::2] << 4) | nibbles[:, 1::2]).astype(np.uint8).tobytes() + mask


def icon_file(kind, entries, depth_in_list=True):
    """kind 1 is an icon, 2 a cursor (which keeps its hotspot where an icon has planes and depth)."""
    out, at = struct.pack("<HHH", 0, kind, len(entries)), 6 + 16 * len(entries)
    for size, depth, blob in entries:
        words = (3, 5) if kind == 2 else (1, depth if depth_in_list else 0)
        out += struct.pack("<BBBBHHII", size, size, 16 if depth == 4 else 0, 0, *words, len(blob), at)
        at += len(blob)
    return out + b"".join(blob for _, _, blob in entries)


art = photo(32, 32, seed=9)
fade = np.tile(np.linspace(0, 255, 32).astype(np.uint8), (32, 1))            # smooth transparency, left to right
deep, coarse = icon_entry(32, 32, art, fade), icon_entry(32, 4, art)
for label, blob in (("16 colours first", icon_file(1, [(32, 4, coarse), (32, 32, deep)])),
                    ("16 colours last", icon_file(1, [(32, 32, deep), (32, 4, coarse)])),
                    ("depth left out of the list", icon_file(1, [(32, 4, coarse), (32, 32, deep)], depth_in_list=False))):
    store = opened(put("depths.ico", blob))
    assert (store.width, store.height) == (32, 32) and worst(store.full, on_page(art, fade)) <= 1, label
big_art = photo(48, 48, seed=10)
big_fade = np.tile(np.linspace(0, 255, 48).astype(np.uint8), (48, 1))
store = opened(put("sizes.cur", icon_file(2, [(32, 32, deep), (48, 32, icon_entry(48, 32, big_art, big_fade))])))
assert (store.width, store.height) == (48, 48) and worst(store.full, on_page(big_art, big_fade)) <= 1
assert "CUR" in store.how and store.full[5, 0].tolist() == list(formats.PAGE)    # fully transparent: the page
store = opened(put("one.cur", icon_file(2, [(32, 32, deep)])))
assert worst(store.full, on_page(art, fade)) <= 1
print("ICO and CUR: the biggest picture at its greatest depth, smooth transparency kept, cursors included")

# -- AVIF ----------------------------------------------------------------------------------
sample = photo(48, 72, seed=11)
for turn in range(1, 9):
    # Stored turned, with a note of the way up (Pillow writes it as the format's own turn and mirror).
    back = {1: None, 2: Image.Transpose.FLIP_LEFT_RIGHT, 3: Image.Transpose.ROTATE_180,
            4: Image.Transpose.FLIP_TOP_BOTTOM, 5: Image.Transpose.TRANSPOSE, 6: Image.Transpose.ROTATE_90,
            7: Image.Transpose.TRANSVERSE, 8: Image.Transpose.ROTATE_270}[turn]
    stored = Image.fromarray(sample) if back is None else Image.fromarray(sample).transpose(back)
    exif = Image.Exif()
    exif[0x0112] = turn
    path = tmp(f"turn{turn}.avif")
    stored.save(path, quality=95, subsampling="4:4:4", exif=exif)
    store = opened(path)
    assert "imagecodecs" in store.how and (store.width, store.height) == (72, 48), (turn, store.how, store.width)
    assert np.abs(store.full.astype(int) - sample).mean() < 2.5, (turn, np.abs(store.full.astype(int) - sample).mean())
for depth in (8, 10, 12):
    data = sample if depth == 8 else (sample.astype(np.uint16) << (depth - 8)) | (sample >> (16 - depth))
    store = opened(put(f"deep{depth}.avif", imagecodecs.avif_encode(data, level=95, bitspersample=depth)))
    assert store.bits == depth and np.abs(store.full.astype(int) - sample).mean() < 2.5, (depth, store.bits)
store = opened(put("mono.avif", imagecodecs.avif_encode(sample[:, :, 0].copy(), level=95)))
assert store.grey and np.abs(store.full[:, :, 0].astype(int) - sample[:, :, 0]).mean() < 2.5
fade = np.tile(np.linspace(0, 255, 72).astype(np.uint8), (48, 1))
store = opened(put("clear.avif", imagecodecs.avif_encode(np.dstack([sample, fade]), level=95)))
assert np.abs(store.full.astype(int) - on_page(sample, fade)).mean() < 2.5
path = tmp("tagged.avif")
Image.fromarray(sample).save(path, quality=90, icc_profile=im.srgb_profile_bytes())
assert opened(path).icc == im.srgb_profile_bytes()
path = tmp("moving.avif")
Image.fromarray(sample).save(path, save_all=True, append_images=[Image.fromarray(sample[::-1].copy())], quality=95,
                             subsampling="4:4:4")
store = opened(path)
assert (store.width, store.height) == (72, 48) and np.abs(store.full.astype(int) - sample).mean() < 2.5
print("AVIF: all eight orientations upright, 8, 10 and 12 bits, grey, transparent, tagged, animated (first frame)")

# -- camera RAW: never the small preview inside it ------------------------------------------
for ext in (".nef", ".dng", ".arw"):
    path = tmp("camera" + ext)
    with tifffile.TiffWriter(path) as writer:                 # laid out like a RAW: preview first, sensor data in a sub-file
        writer.write(photo(30, 40), photometric="rgb", subfiletype=1, subifds=1, metadata=None)
        writer.write(np.zeros((300, 400), np.uint16), photometric="minisblack", subfiletype=0, metadata=None)
    try:
        store = im.ImageStore.open(path)
    except formats.Unreadable as exc:
        assert exc.final and "RAW" in str(exc) and "Raw Image Extension" in str(exc), str(exc)
        assert "0x" not in str(exc), str(exc)                 # Windows' error number is put into words
    else:
        assert store.done.wait(30)
        assert (store.width, store.height) == (400, 300), "the preview was shown as if it were the photo"
print("camera RAW that Windows turns down: refused with what to do, not shown as its 40 px preview")
print("ALL OK")
