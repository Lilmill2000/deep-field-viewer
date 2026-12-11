"""PNGs from elsewhere and JPEGs with restart markers, read on every core by
dfv_core.dll, and JPEGs written by jpeg_parallel: each must come out as the
libvips road it replaces had it (the road taken without the DLL, checked here
by switching the DLL off for one open):

  - PNG of every kind (8/16-bit, grey, palette, tRNS, alpha, interlaced, with
    and without a profile, pHYs, sRGB, gAMA): same pixels (alpha laid on the
    page within one level), profile, resolution; a damaged or cut-short file
    shown as far as it goes with the same warning; cancelled loads stop;
    a PNG too big for memory, an APNG and one stored turned stay on libvips.
  - DRI JPEG in all 8 EXIF orientations, 4:4:4 and 4:2:0, restart intervals
    near and far apart: same pixels, size, profile and resolution; damage
    between two markers and markers out of place still warn.
  - JPEG export: opens in Pillow, libvips, Qt and Windows' own decoder; same
    pixels as libvips' file; resolution and profile kept; progress, cancel
    and no .part left behind; crops read in place.
Then the whole file runs again against a copy of the engine with no DLL.
"""
import io
import os
import re
import shutil
import struct
import subprocess
import sys
import threading
import zlib

import imagecodecs
import pyvips
from PIL import Image

from _util import REPO, formats, im, load, np, opened, photo, png_chunk, raises, rgb_profile, tmp

native = im.native
DLL = native.available and native.extras
BARE = os.environ.get("DFV_BARE") == "1"
srgb = im.srgb_profile_bytes()
adobe = rgb_profile("Adobe RGB (1998)", "adobe", 2.2)


class libvips_road:
    """The road every PNG and JPEG took before this engine: dfv_core.dll switched off for a while."""

    def __enter__(self):
        self.was = native.available
        native.available = False

    def __exit__(self, *exc):
        native.available = self.was


def put(name, blob):
    path = tmp(name)
    with open(path, "wb") as fh:
        fh.write(bytes(blob))
    return path


def both(path):
    """(store on this engine's road, store on the libvips road), both loaded."""
    ours = load(path)
    with libvips_road():
        theirs = load(path)
    return ours, theirs


def same_facts(ours, theirs, label):
    assert (ours.width, ours.height) == (theirs.width, theirs.height), label
    assert ours.icc == theirs.icc, (label, "profile")
    assert ours.ppi == theirs.ppi, (label, ours.ppi, theirs.ppi)
    assert ours.grey == theirs.grey and ours.bits == theirs.bits, (label, ours.grey, theirs.grey, ours.bits, theirs.bits)
    assert ours.warning == theirs.warning, (label, ours.warning, theirs.warning)
    assert (ours.error is None) == (theirs.error is None), (label, ours.error, theirs.error)


def most_apart(a, b):
    return int(np.abs(a.astype(int) - b.astype(int)).max())


# -- PNG: every kind, as libvips had it ------------------------------------------------------
H, W = 333, 517                     # (neither a multiple of a band nor of 8)
pic = photo(H, W, seed=5)
wide = (pic.astype(np.uint16) * 257 + np.arange(W, dtype=np.uint16)[None, :, None] % 200)
alpha = (np.arange(W)[None, :] * 255 // (W - 1) * np.ones((H, 1), int)).astype(np.uint8)


def vips_png(arr, **kw):
    h, w = arr.shape[:2]
    bands = 1 if arr.ndim == 2 else arr.shape[2]
    fmt = "ushort" if arr.dtype == np.uint16 else "uchar"
    img = pyvips.Image.new_from_memory(np.ascontiguousarray(arr), w, h, bands, fmt)
    img = img.copy(interpretation=("grey16" if fmt == "ushort" else "b-w") if bands <= 2 else
                   ("rgb16" if fmt == "ushort" else "srgb"))
    return img.pngsave_buffer(**kw)


def pil_png(img, **kw):
    out = io.BytesIO()
    img.save(out, "PNG", **kw)
    return out.getvalue()


def with_chunks(blob, *chunks):
    """blob with chunks put in just after IHDR."""
    return blob[:33] + b"".join(chunks) + blob[33:]


grey = pic[..., 1]
rgba = np.dstack([pic, alpha])
pal = Image.fromarray(pic).quantize(64)
pal_t = pal.copy()
pal_t.info["transparency"] = 3
kinds = {
    "rgb8": pil_png(Image.fromarray(pic)),
    "rgb8 300 ppi + Adobe RGB": pil_png(Image.fromarray(pic), dpi=(300, 300), icc_profile=adobe),
    "rgb8 sRGB chunk": with_chunks(pil_png(Image.fromarray(pic)), png_chunk(b"sRGB", b"\0")),
    "rgb8 gAMA chunk": with_chunks(pil_png(Image.fromarray(pic)), png_chunk(b"gAMA", struct.pack(">I", 45455))),
    "rgb8 pHYs unit 0": with_chunks(pil_png(Image.fromarray(pic)), png_chunk(b"pHYs", struct.pack(">IIB", 3, 3, 0))),
    "rgb8 25.4 ppi": with_chunks(pil_png(Image.fromarray(pic)), png_chunk(b"pHYs", struct.pack(">IIB", 1000, 1000, 1))),
    "rgb8 interlaced": vips_png(pic, interlace=True),
    "rgb16": vips_png(wide),
    "rgb16 interlaced": vips_png(wide, interlace=True),
    "grey8": pil_png(Image.fromarray(grey)),
    "grey16": vips_png(wide[..., 0]),
    "grey1": pil_png(Image.fromarray(grey > 128)),
    "grey + alpha": vips_png(np.dstack([grey, alpha])),
    "palette": pil_png(pal),
    "palette + tRNS": pil_png(pal_t, transparency=3),
    "rgba8": pil_png(Image.fromarray(rgba)),
    "rgba16 + profile": vips_png(np.dstack([wide, alpha.astype(np.uint16) * 257])),
    "rgba8 interlaced": vips_png(rgba, interlace=True),
}
for label, blob in kinds.items():
    path = put(label.replace(" ", "_").replace("+", "and") + ".png", blob)
    ours, theirs = both(path)
    assert ours.error is None and theirs.error is None, (label, ours.error, theirs.error)
    assert ours.how == ("PNG via dfv_core" if DLL else "PNG via libvips"), (label, ours.how)
    same_facts(ours, theirs, label)
    # Laying what is transparent on the page rounds a little differently: within one level.
    slack = 1 if "alpha" in label or "rgba" in label or "tRNS" in label else 0
    assert most_apart(ours.full, theirs.full) <= slack, (label, most_apart(ours.full, theirs.full))
    assert all((ours.levels[k] == im._half(ours.levels[k - 1])[:ours.levels[k].shape[0], :ours.levels[k].shape[1]]).all()
               for k in range(1, len(ours.levels))), (label, "pyramid")
print(f"PNG: {len(kinds)} kinds, pixels, profile, resolution, bits and warnings as libvips had them")

# The facts libvips reports, kept as they were (they are what the app has always shown).
facts = {label: load(tmp(label.replace(" ", "_").replace("+", "and") + ".png")) for label in
         ("rgb8", "rgb8 300 ppi + Adobe RGB", "rgb8 pHYs unit 0", "rgb8 25.4 ppi", "rgb16", "grey8")}
assert facts["rgb8 300 ppi + Adobe RGB"].icc == adobe and abs(facts["rgb8 300 ppi + Adobe RGB"].ppi - 300) < 0.01
assert facts["rgb8 25.4 ppi"].ppi is None and facts["rgb16"].bits == 16 and facts["grey8"].grey

# -- PNG: damaged and cut short ---------------------------------------------------------------
plain = kinds["rgb8"]
first_idat = plain.index(b"IDAT") - 4
end_of_idat = first_idat + 8 + struct.unpack(">I", plain[first_idat:first_idat + 4])[0]
bad_crc = bytearray(plain)
bad_crc[end_of_idat] ^= 0xFF                # the IDAT chunk's checksum
cases = {"bad checksum": bad_crc, "cut short": plain[:int(len(plain) * 0.6)],
         "no end": plain[:-12], "half the pixel data": plain[:first_idat + 8 + (end_of_idat - first_idat) // 2]}
# (A file far too short for its size is refused before any reader is chosen, as before.)
raises(formats.Damaged, im.ImageStore.open, put("header_only.png", plain[:first_idat]))
for label, blob in cases.items():
    ours, theirs = both(put(label.replace(" ", "_") + ".png", blob))
    # The same sentence; what is in its brackets is the DLL's own words rather than libpng's
    # ("vipspng: libpng read error" says less than "a checksum does not match").
    assert re.sub(r"\(.*?\)", "()", ours.warning or "") == re.sub(r"\(.*?\)", "()", theirs.warning or ""), \
        (label, ours.warning, theirs.warning)
    assert (ours.error is None) == (theirs.error is None), (label, ours.error, theirs.error)
    if ours.error is None:
        good = int((np.abs(ours.full.astype(int) - pic).max(axis=(1, 2)) == 0).sum())
        theirs_good = int((np.abs(theirs.full.astype(int) - pic).max(axis=(1, 2)) == 0).sum())
        assert good >= theirs_good - 8, (label, good, theirs_good)   # (as far as libvips got, or about)
        if label == "cut short":
            assert ours.warning == im.DAMAGED_PART and 50 < good < H, (label, good)
        elif label == "bad checksum":
            assert ours.warning and ours.warning.startswith("This file is slightly damaged"), ours.warning
print("PNG: damaged and cut-short files shown as far as they go, with libvips' warnings")

# -- PNG: what stays on libvips ---------------------------------------------------------------
big = put("big.png", pil_png(Image.fromarray(photo(1500, 2000, seed=6))))
# Not room for the whole picture: libvips reads it a few rows at a time (a pyramid only).
store = load(big, ram=4_000_000)
assert store.error is None and store.how == "PNG via libvips" and store.top > 0, (store.how, store.top)
# Room for the picture but little for the decoder's own working memory: dfv_core.dll
# still decodes it, on as few threads as fit (one streams, in next to nothing).
need = 2000 * 1500 * 3
store = load(big, ram=int(need + 40e6 / im.WORK_SHARE))
assert store.error is None and store.how == ("PNG via libvips" if BARE else "PNG via dfv_core"), store.how
assert im.png_decode_threads(0) == im.png_decode_threads(20e6) == 1
# (On a PC with few cores 200 MB may already be enough for all of them: then the two are equal.)
_cap = min(im.PNG_DECODE_THREADS, im.worker_count())
_some, _all = im.png_decode_threads(200e6), im.png_decode_threads(4e9)
assert 1 < _some <= _all == _cap and (_some < _all or im.png_decode_work(_cap) <= 200e6), (_some, _all, _cap)
for n in range(2, 33):      # the measured need (see png_decode_work) with room to spare
    assert im.png_decode_work(n) >= {4: 142, 8: 215, 16: 313, 32: 384}.get(n, 0) * 1.05 * 2**20, n
# Stored turned (an eXIf chunk): libvips, which turns it.
exif = Image.Exif()
exif[0x0112] = 6
turned = pil_png(Image.fromarray(pic), exif=exif.tobytes())
ours, theirs = both(put("turned.png", turned))
assert ours.how == "PNG via libvips" and (ours.width, ours.height) == (H, W) and (ours.full == theirs.full).all()
# APNG: as before (its first frame, by whichever reader had it).
frames = [Image.fromarray(pic), Image.fromarray(255 - pic)]
anim = io.BytesIO()
frames[0].save(anim, "PNG", save_all=True, append_images=frames[1:])
ours, theirs = both(put("anim.png", anim.getvalue()))
assert ours.how == theirs.how and (ours.full == theirs.full).all(), (ours.how, theirs.how)
# The app's own PNGs keep the slab reader.
formats.write_png(tmp("own.png"), pic)
assert opened(tmp("own.png")).how == ("parallel PNG" if native.available else opened(tmp("own.png")).how)
print("PNG: too big to hold, not room for the decoder, stored turned, APNG and the app's own: the roads they had")

# -- PNG: cancelled ---------------------------------------------------------------------------
huge = put("huge.png", pil_png(Image.fromarray(np.tile(photo(1000, 1000, seed=7), (6, 6, 1))), compress_level=1))
store = im.ImageStore.open(huge)
store.cancel()
assert store.done.wait(30) and store.error is None and store.cancelled
assert not store.band_done.all(), "a cancelled load stops before its end"
print("PNG: a cancelled load stops")

# -- JPEG with restart markers ----------------------------------------------------------------
JH, JW = 1100, 1450
jpic = photo(JH, JW, seed=8)


def jpeg_bytes(arr, orientation=1, **kw):
    out = io.BytesIO()
    if orientation != 1:
        exif = Image.Exif()
        exif[0x0112] = orientation
        kw["exif"] = exif.tobytes()
    Image.fromarray(arr).save(out, "JPEG", quality=90, **kw)
    return out.getvalue()


parallel = "parallel JPEG" if native.available and getattr(native, "checks", False) else "JPEG via libvips"
layouts = {"4:4:4, every 3 rows of blocks": dict(subsampling=0, restart_marker_rows=3),
           "4:2:0, every 5": dict(subsampling=2, restart_marker_rows=5),
           "4:2:0, every 33 (decoded run by run)": dict(subsampling=2, restart_marker_rows=33)}
for layout, kw in layouts.items():
    for turn in range(1, 9):
        path = put(f"dri_{turn}_{kw['restart_marker_rows']}.jpg",
                   jpeg_bytes(jpic, turn, dpi=(240, 240), icc_profile=adobe if turn % 2 else None, **kw))
        ours, theirs = both(path)
        label = (layout, turn)
        assert ours.error is None and theirs.error is None, (label, ours.error, theirs.error)
        assert ours.how == parallel and theirs.how == "JPEG via libvips", (label, ours.how)
        same_facts(ours, theirs, label)
        assert (ours.full == theirs.full).all(), (label, most_apart(ours.full, theirs.full))
        assert (ours.width, ours.height) == ((JH, JW) if turn >= 5 else (JW, JH)), label
        assert all((ours.levels[k] == im._half(ours.levels[k - 1])[:ours.levels[k].shape[0], :ours.levels[k].shape[1]]).all()
                   for k in range(1, len(ours.levels))), (label, "pyramid")
print(f"JPEG with restart markers: {len(layouts)} layouts x 8 orientations, as libvips had them")

# Restart markers mid-row (every 7 blocks, 91 to a row: a row starts on one every 7 rows,
# which is enough), and none at all (libvips).
for label, kw, how in (("markers mid-row", dict(restart_marker_blocks=7), parallel),
                       ("no markers", {}, "JPEG via libvips")):
    ours, theirs = both(put(label.replace(" ", "_") + ".jpg", jpeg_bytes(jpic, **kw)))
    assert ours.how == how and (ours.full == theirs.full).all() and ours.warning is None, (label, ours.how)

# Damage: between two markers (the run is drawn as far as it goes, with a warning), and a
# marker lost (the markers don't add up: libvips reads it, as any damaged JPEG).
good = jpeg_bytes(jpic, subsampling=2, restart_marker_rows=5)
scan = good.index(b"\xff\xda")
rst = [i for i in range(scan, len(good) - 1) if good[i] == 0xFF and 0xD0 <= good[i + 1] <= 0xD7]
hit = bytearray(good)
middle = (rst[3] + rst[4]) // 2
del hit[middle:middle + 40]                 # 40 bytes gone from the fourth run of rows
ours, theirs = both(put("hit.jpg", hit))
# libjpeg draws what it can of the run and the next one starts afresh at its marker, so the
# pixels are libvips' own. The DLL's check finds the damage; libvips hears libjpeg's
# warning about it, which comes only as the image is freed.
assert ours.error is None and ours.how == parallel and (ours.full == theirs.full).all(), ours.how
assert ours.warning == im.DAMAGED_PART, ours.warning
lost = bytearray(good)
lost[rst[6] + 1] = 0x00                     # a restart marker turned into a stuffed byte
ours, theirs = both(put("lost.jpg", lost))
assert ours.how == "JPEG via libvips" and ours.warning == theirs.warning and (ours.full == theirs.full).all()
# libjpeg's "Corrupt JPEG data" reaches libvips' log only as the image is freed: still heard.
assert ours.warning == im.DAMAGED_PART, ours.warning
cutj = good[:int(len(good) * 0.6)]
ours, theirs = both(put("cut.jpg", cutj))
assert ours.how == "JPEG via libvips" and ours.warning == theirs.warning == im.DAMAGED_PART
print("JPEG with restart markers: damage between markers warns; markers lost or cut short go to libvips")

# Cancelled.
bigj = put("big_dri.jpg", jpeg_bytes(np.tile(jpic, (4, 4, 1)), subsampling=0, restart_marker_rows=2))
store = im.ImageStore.open(bigj)
store.cancel()
assert store.done.wait(30) and store.error is None and not store.band_done.all()
os.rename(bigj, bigj + ".x")                # nothing holds the file open after a cancelled load
os.rename(bigj + ".x", bigj)
ours = opened(bigj)
assert ours.how == parallel and ours.warning is None
os.rename(bigj, bigj + ".x")                # nor after a whole one (its memory map is closed)
print("JPEG with restart markers: a cancelled load stops; the file is let go")

# -- JPEG export ------------------------------------------------------------------------------
src = put("src.png", pil_png(Image.fromarray(jpic), dpi=(254.5, 254.5), icc_profile=adobe))
store = opened(src)


def exported(name, **kw):
    path = tmp(name)
    seen = []
    info = im.export_image(store, path, fmt="jpeg", on_progress=seen.append, **kw)
    assert not os.path.exists(path + ".part")
    assert seen and all(0 <= p <= 100 for p in seen) and seen == sorted(seen), seen[:20]
    return path, info


def opens_everywhere(path, want):
    from PySide6.QtGui import QImage
    blob = open(path, "rb").read()
    pil = np.asarray(Image.open(path).convert("RGB"))
    vi = pyvips.Image.new_from_file(path, access="sequential")
    vips = np.ndarray(buffer=vi.write_to_memory(), dtype=np.uint8, shape=(vi.height, vi.width, vi.bands))
    wic = imagecodecs.wic_decode(blob)[..., :3]
    q = QImage(path)
    assert not q.isNull(), path
    q = q.convertToFormat(QImage.Format.Format_RGB888)
    qt = np.frombuffer(q.constBits(), np.uint8).reshape(q.height(), q.bytesPerLine())[:, :q.width() * 3]
    qt = qt.reshape(q.height(), q.width(), 3)
    for who, got in (("Pillow", pil), ("libvips", vips), ("Qt", qt), ("WIC", wic)):
        assert got.shape == want.shape, (who, got.shape)
        assert most_apart(got, want) <= 3, (who, most_apart(got, want))     # (decoders round a little apart)


for q in (40, 90, 95, 100):
    path, info = exported(f"q{q}.jpg", quality=q)
    with libvips_road():
        ref, _ = exported(f"q{q}_vips.jpg", quality=q)
    back, theirs = opened(path), opened(ref)
    assert (back.full == theirs.full).all(), (q, most_apart(back.full, theirs.full))     # the same pixels
    assert back.icc == theirs.icc == adobe and back.ppi == theirs.ppi and abs(back.ppi - 254.5) < 0.01, (back.ppi, theirs.ppi)
    assert back.how == parallel, back.how
    with Image.open(path) as f:
        assert f.getexif().get(0x0112, 1) == 1 and abs(f.info["dpi"][0] - 254.5) < 0.01
    opens_everywhere(path, back.full)
# A crop narrower than the picture is read in place, rows apart; and a resized one.
path, info = exported("crop.jpg", box=(700, 500, 600, 400), out_size=(600, 400), quality=95)
crop = opened(path)
with libvips_road():
    ref, _ = exported("crop_vips.jpg", box=(700, 500, 600, 400), out_size=(600, 400), quality=95)
assert (crop.full == opened(ref).full).all() and crop.full.shape == (400, 600, 3)
path, info = exported("small.jpg", out_size=(725, 550), quality=95)
assert opened(path).full.shape == (550, 725, 3)
# Cancelled at its first sign of life: no file, no .part.
stop = threading.Event()
raises(im.Cancelled, im.export_image, store, tmp("stopped.jpg"), fmt="jpeg", cancel=stop,
       on_progress=lambda p: stop.set())
assert not os.path.exists(tmp("stopped.jpg")) and not os.path.exists(tmp("stopped.jpg.part"))
assert formats.saver(formats.SAVE["jpeg"]) == ("array" if DLL else "vips")
print("JPEG export: the same pixels, profile and resolution as libvips' file; opens in Pillow, libvips, Qt, WIC;"
      " progress, cancel, crops")

# -- dfv_core.dll turning a job down: the road without it, never a failure --------------------
class refusing:
    """native.<name> (or jpeg_parallel.<name>) raising `exc` for a while."""

    def __init__(self, module, name, exc):
        self.module, self.name, self.exc = module, name, exc

    def __enter__(self):
        self.was = getattr(self.module, self.name)

        def refuse(*args, **kw):
            raise self.exc("refused (test)")
        setattr(self.module, self.name, refuse)

    def __exit__(self, *exc):
        setattr(self.module, self.name, self.was)


if DLL:
    import jpeg_parallel
    png_path = tmp("rgb8.png")
    with libvips_road():
        want = load(png_path).full.copy()
    for exc in (ValueError, MemoryError, OSError):
        with refusing(native, "png_decode", exc):
            store = opened(png_path)
        assert store.how == "PNG via libvips" and store.warning is None and (store.full == want).all(), (exc, store.how)
    dri = tmp("dri_1_5.jpg")
    with libvips_road():
        want = load(dri).full.copy()
    for module, name in ((jpeg_parallel, "locate"), (jpeg_parallel, "decode_rows")):
        for exc in (ValueError, MemoryError):
            with refusing(module, name, exc):
                store = opened(dri)
            assert store.how == "JPEG via libvips" and store.warning is None and (store.full == want).all(), (name, exc)
    with refusing(native, "jpeg_check", MemoryError):       # the check has nothing to say: the pixels stand
        store = opened(dri)
    assert store.how == "parallel JPEG" and store.warning is None and (store.full == want).all()
    store = opened(src)
    with libvips_road():
        ref, _ = exported("ref.jpg", quality=95)
    for name in ("jpeg_strip", "jpeg_count", "jpeg_optimal_table"):
        for exc in (ValueError, MemoryError):
            with refusing(native, name, exc):
                path, info = exported(f"refused_{name}.jpg", quality=95)
            assert (opened(path).full == opened(ref).full).all(), (name, exc)
    for exc in (MemoryError,):
        with refusing(native, "png_write", exc):
            path = tmp("refused.png")
            im.export_image(store, path, fmt="png")
        back = opened(path)
        assert (back.full == store.full).all() and back.icc == store.icc and abs(back.ppi - 254.5) < 0.01
    print("refused by dfv_core.dll (ValueError, MemoryError): PNG and JPEG read by libvips, written without it")

# -- the same again without the DLL -------------------------------------------------------------
if DLL and not BARE:
    bare = tmp("engine-without-dll")
    os.makedirs(bare)
    for name in os.listdir(REPO):
        if name.endswith(".py"):
            shutil.copy(os.path.join(REPO, name), bare)
    done = subprocess.run([sys.executable, os.path.abspath(__file__)],
                          env=dict(os.environ, DFV_ENGINE=bare, DFV_BARE="1"), stdout=subprocess.PIPE,
                          stderr=subprocess.STDOUT, text=True, encoding="utf-8", errors="replace", timeout=600)
    assert done.returncode == 0 and done.stdout.rstrip().endswith("ok"), done.stdout[-4000:]
    print("without the DLL: every PNG and JPEG on libvips, as before")
print("ok")
