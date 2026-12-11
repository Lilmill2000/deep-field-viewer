"""Files built to hurt: a renamed PostScript file must never reach Ghostscript,
small files must not inflate to gigabytes, headers must not be believed about
sizes the file can't back up, and a stream of damaged files must all end in
either a picture or an error - never a hang."""
import os
import random
import subprocess
import threading
import time
import zlib

import imagecodecs
import tifffile
from PIL import Image

from _util import (deflated_zeros, formats, im, limit_memory, load, np, opened, peak_mb, photo, png_chunk,
                   png_file, raises, tmp, write_fits)

limit_memory(6)   # nothing below should come near this; a regression gets a MemoryError, not the PC's memory

# -- small files that inflate without end ---------------------------------------------
# (first, while this process is still small: the check is how far its peak memory rises)
BOMB = 400 << 20
bomb_profile = png_chunk(b"iCCP", b"ICC Profile\0\0" + deflated_zeros(BOMB))
for label, chunks in (("ordinary PNG", [bomb_profile]),
                      ("PNG dressed as one of the app's own",
                       [bomb_profile, png_chunk(formats.PNG_SLAB_CHUNK, b"\x01\0\0\0\x80")])):
    path = tmp("iccp_bomb.png")
    with open(path, "wb") as fh:
        fh.write(png_file(1, 1, chunks))
    before, started = peak_mb(), time.perf_counter()
    info = formats.read_png_slabs(path)
    assert info is None or info["icc"] is None
    try:
        store = load(path)
        assert store.error is not None or store.icc is None or len(store.icc) < formats.PNG_ICC_MAX
    except Exception:
        pass   # refused is fine too; what matters is what it cost
    grew, took = peak_mb() - before, time.perf_counter() - started
    assert grew < 150 and took < 5, f"{label}: memory rose {grew:.0f} MB in {took:.1f} s"
print("PNG profile that inflates to 400 MB: read stops at 16 MB")

path = tmp("slab_bomb.png")       # 64 x 256 px "own" PNG whose two slabs each inflate to 400 MB
with open(path, "wb") as fh:
    fh.write(b"\x89PNG\r\n\x1a\n" + png_chunk(b"IHDR", b"\0\0\0\x40" + b"\0\0\1\0" + b"\x08\x02\0\0\0")
             + png_chunk(formats.PNG_SLAB_CHUNK, b"\x01\0\0\0\x80")
             + png_chunk(b"IDAT", b"\x78\x9c" + deflated_zeros(BOMB, raw=True))
             + png_chunk(b"IDAT", deflated_zeros(BOMB, raw=True))
             + png_chunk(b"IDAT", b"\0\0\0\x01") + png_chunk(b"IEND", b""))
before = peak_mb()
store = load(path)
assert store.how == "parallel PNG" and isinstance(store.error, formats.Damaged), (store.how, store.error)
assert "damaged" in str(store.error) and "slab" not in str(store.error)     # in the user's words, not the reader's
# (the reason as the reader gave it: dfv_core.dll's, or without the DLL the Python reader's)
assert isinstance(store.error.__cause__, ValueError), repr(store.error.__cause__)
assert "the size it should" in str(store.error.__cause__) or "not the size" in str(store.error.__cause__)
assert peak_mb() - before < 150, f"memory rose {peak_mb() - before:.0f} MB"
del store
print("PNG slabs that inflate to 400 MB each: stopped at the size the header gives")

# A real profile, and one just over the limit, in the app's own PNG.
pixels = photo(300, 200)
srgb = im.srgb_profile_bytes()
path = tmp("own.png")
formats.write_png(path, pixels, icc=srgb, ppi=300)
store = opened(path)
assert store.how == "parallel PNG" and store.icc == srgb and (store.full == pixels).all()
formats.write_png(path, pixels, icc=os.urandom(formats.PNG_ICC_MAX + 1))
store = opened(path)
assert store.how == "parallel PNG" and store.icc is None and (store.full == pixels).all()

# -- TIFF tags that claim more than the file holds --------------------------------------
small = photo(64, 160)
for label, kw, rows in (("deflate strips", dict(compression="zlib", rowsperstrip=8), 4_000_000_000),
                        ("deflate strips", dict(compression="zlib", rowsperstrip=8), 40_000_000),
                        ("lzw tiles", dict(compression="lzw", tile=(64, 64)), 400_000_000),
                        ("packbits strips", dict(compression="packbits", rowsperstrip=16), 133_693_447)):
    path = tmp("tall.tif")
    tifffile.imwrite(path, small, photometric="rgb", **kw)
    assert (opened(path).full == small).all()
    with tifffile.TiffFile(path, mode="r+") as tif:
        tif.pages[0].tags["ImageLength"].overwrite(rows)
    started = time.perf_counter()
    try:
        store = im.ImageStore.open(path, workers=4, ram=2 * 1024**3)
    except Exception:
        store = None                       # refused: the usual outcome
    else:
        # Whoever took it, it was not the one-task-per-band loader with millions of bands queued.
        assert "libvips" in store.how, (label, rows, store.how, len(store.band_done))
        store.cancel()
        assert store.done.wait(20), (label, rows)
    assert time.perf_counter() - started < 20, (label, rows)
print("TIFFs claiming up to four billion rows with a handful of strips: not queued band by band")

path = tmp("count.tif")
tiny = photo(8, 8)
for label, big, claim in (("classic TIFF", False, 4_000_000_000), ("BigTIFF", True, 2 * 10**12)):
    tifffile.imwrite(path, tiny, photometric="rgb", compression="zlib", bigtiff=big)
    with tifffile.TiffFile(path, mode="r+") as tif:
        tif.pages[0].tags["StripByteCounts"].overwrite(claim)
    before = peak_mb()
    # A strip that ends past the end of the file is what a file cut short looks
    # like, so it is refused in plain words (libtiff refuses such a strip too).
    error = raises(formats.Damaged, im.ImageStore.open, path)
    assert "incomplete" in str(error) and "fresh copy" in str(error), str(error)
    del error
    assert peak_mb() - before < 150, f"{label}: memory rose {peak_mb() - before:.0f} MB"
print("strip said to be gigabytes long: refused as incomplete, and nothing that size is reserved")

# -- a PNG header claiming millions of rows the file can't possibly hold --------------------
ordinary = tmp("ordinary.png")
Image.fromarray(photo(200, 160)).save(ordinary)
with open(ordinary, "rb") as fh:
    body = fh.read()
for rows in (3_670_216, 0x7FFFFFFF):
    header = body[12:20] + rows.to_bytes(4, "big") + body[24:29]             # IHDR with a new height
    path = tmp("tall_claim.png")
    with open(path, "wb") as fh:
        fh.write(body[:12] + header + zlib.crc32(header).to_bytes(4, "big") + body[33:])
    started = time.perf_counter()
    error = raises(formats.Damaged, im.ImageStore.open, path, ram=64 * 1024**3)
    assert "too small" in str(error) and "fresh copy" in str(error), str(error)
    assert time.perf_counter() - started < 3
    del error
    os.remove(path)                        # and the file is let go of
# Honest pictures that compress about as far as deflate can go are not caught by it.
for label, image in (("one flat colour", Image.new("RGB", (3000, 3000), (20, 40, 60))),
                     ("1 bit a pixel, blank", Image.new("1", (4000, 4000), 0)),
                     ("16 colours, blank", Image.new("P", (3000, 3000), 0))):
    path = tmp("flat.png")
    image.save(path, optimize=True)
    assert not formats.png_size_impossible(path), label
    store = opened(path)
    assert (store.width, store.height) == image.size, label
    del store
print("PNG claiming rows the file can't hold: refused at once; flat honest PNGs still open")

# -- only chosen Pillow readers, whatever the file is called ------------------------------
started_programs = []
real_popen = subprocess.Popen


class WatchedPopen(real_popen):
    def __init__(self, args, *a, **kw):
        started_programs.append(args)
        raise AssertionError(f"a program was started: {args}")


subprocess.Popen = WatchedPopen
try:
    eps = (b"%!PS-Adobe-3.0 EPSF-3.0\n%%BoundingBox: 0 0 64 64\n%%EndComments\n"
           b"(this would be run by Ghostscript) print flush\nshowpage\n%%EOF\n")
    wmf = (b"\xd7\xcd\xc6\x9a\0\0" + b"\0\0\0\0\x64\0\x64\0" + b"\x48\0" + b"\0" * 6
           + b"\x01\0\x09\0" + b"\0" * 40)
    for body, kind in ((eps, "EPS"), (wmf, "WMF")):
        for name in ("holiday.jpg", "scan.ppm", "layers.psd", "noext", "photo.png", "raw.cr2"):
            path = tmp("fake_" + name)
            with open(path, "wb") as fh:
                fh.write(body)
            raises(Exception, formats._pillow_open, path)
            assert formats.probe_size(path) is None
            message = str(raises(Exception, im.ImageStore.open, path))
            assert "Ghostscript" not in message and "gswin" not in message, message
        try:    # the samples are the real thing: Pillow left to itself knows them
            assert Image.open(path).format == kind
        except Exception as exc:
            print(f"   (this Pillow no longer recognises the {kind} sample: {exc})")
finally:
    subprocess.Popen = real_popen
assert not started_programs
Image.init()
assert {"EPS", "WMF"} <= set(Image.ID), "Pillow has both readers, so leaving them out is this app's doing"
assert not {"EPS", "WMF", "FITS", "MPEG", "HDF5", "GRIB", "BUFR"} & set(formats.PILLOW_FORMATS)
print("PostScript and metafiles under picture names: never handed to Pillow's EPS or WMF readers")

# -- a stream of damaged files: every one ends as a picture or an error --------------------
seeds = {}


def seed(name, write):
    path = tmp("seed_" + name)
    write(path)
    with open(path, "rb") as fh:
        seeds[name] = fh.read()


pic = photo(300, 200, seed=7)
seed("lzw.tif", lambda p: tifffile.imwrite(p, pic, photometric="rgb", compression="lzw", rowsperstrip=64))
seed("zip_tiles.tif", lambda p: tifffile.imwrite(p, pic, photometric="rgb", compression="zlib", tile=(64, 64)))
seed("raw16.tif", lambda p: tifffile.imwrite(p, pic.astype(np.uint16) * 257, photometric="rgb"))
seed("odd_strips.tif", lambda p: tifffile.imwrite(p, pic, photometric="rgb", compression="zlib", rowsperstrip=37))
seed("own.png", lambda p: formats.write_png(p, np.tile(pic, (30, 1, 1)), icc=srgb, ppi=300))
seed("plain.png", lambda p: Image.fromarray(pic).save(p))
seed("photo.jpg", lambda p: Image.fromarray(pic).save(p, quality=90))
seed("sky.fits", lambda p: write_fits(p, pic[:, :, 0].astype(np.int16) * 100))
seed("cube.fits", lambda p: write_fits(p, np.moveaxis(pic, 2, 0)))
for name, data in (("a.jxl", imagecodecs.jpegxl_encode(pic, lossless=True)),
                   ("a.jp2", imagecodecs.jpeg2k_encode(pic, codecformat="jp2", reversible=True)),
                   ("a.qoi", imagecodecs.qoi_encode(pic)), ("a.jxr", imagecodecs.jpegxr_encode(pic)),
                   ("a.hdr", imagecodecs.rgbe_encode(pic.astype(np.float32) / 255)),
                   ("a.exr", imagecodecs.exr_encode(pic.astype(np.float32) / 255))):
    seeds[name] = bytes(data)
for name in ("a.bmp", "a.tga", "a.ppm", "a.gif", "a.webp", "a.pcx", "a.sgi", "a.ico"):
    seed(name, lambda p: Image.fromarray(pic).save(p))
seeds["a.svg"] = (b'<svg xmlns="http://www.w3.org/2000/svg" width="200" height="120">'
                  b'<rect width="200" height="120" fill="#246"/><circle cx="80" cy="60" r="40" fill="#fc3"/></svg>')

INTERESTING = [b"\0\0\0\0", b"\xff\xff\xff\xff", b"\x7f\xff\xff\xff", b"\x80\0\0\0", b"\0\0\0\1", b"\xff\xff\xff\x7f",
               b"\0\0\1\0", b"\0\1\0\0", b"\xff\xff", b"\0\0", b"\x7f\xff", b"\xff\x7f", b"\0", b"\xff", b"\x80", b"\x01"]


def mutate(data, rng):
    d = bytearray(data)
    kind, head = rng.random(), min(len(d), 512)
    if kind < 0.30:      # a few byte changes, mostly in the header
        for _ in range(rng.choice((1, 1, 2, 4, 8))):
            d[rng.randrange(head) if rng.random() < 0.6 else rng.randrange(len(d))] = rng.randrange(256)
    elif kind < 0.60:    # an "interesting" whole number dropped somewhere
        for _ in range(rng.choice((1, 1, 2, 3))):
            value = rng.choice(INTERESTING)
            at = rng.randrange(head) if rng.random() < 0.7 else rng.randrange(len(d))
            d[at:at + len(value)] = value
    elif kind < 0.75:    # cut short
        d = d[:rng.randrange(1, len(d))]
    elif kind < 0.85:    # a run of bytes zeroed or randomised
        at, n = rng.randrange(len(d)), rng.choice((4, 16, 64, 256))
        d[at:at + n] = bytes(n) if rng.random() < 0.5 else bytes(rng.randrange(256) for _ in range(n))
    elif kind < 0.93:    # a piece repeated or removed
        a, b = sorted((rng.randrange(len(d)), rng.randrange(len(d))))
        d = d[:a] + d[a:b] * 2 + d[b:] if rng.random() < 0.5 else d[:a] + d[b:]
    else:                # one bit flipped
        at = rng.randrange(len(d))
        d[at] ^= 1 << rng.randrange(8)
    return bytes(d) or b"\0"


PER_SEED = 14
progress = {"case": "", "since": time.perf_counter(), "finished": False}
tally = {"loaded": 0, "refused": 0, "error reported": 0}
problems = []


def fuzz():
    rng = random.Random(20261210)
    for name in sorted(seeds):
        for k in range(PER_SEED):
            path = tmp(f"fuzz_{k:02d}_{name}")
            with open(path, "wb") as fh:
                fh.write(seeds[name] if k == 0 else mutate(seeds[name], rng))
            progress["case"], progress["since"] = os.path.basename(path), time.perf_counter()
            try:
                store = im.ImageStore.open(path, workers=3, ram=1024**3)
            except BaseException:
                tally["refused"] += 1
            else:
                deadline = time.perf_counter() + 25
                while not store.done.wait(0.02) and store.error is None and time.perf_counter() < deadline:
                    pass
                if store.error is not None:
                    tally["error reported"] += 1
                    if not store.done.wait(5):
                        problems.append(f"{path}: error set but loading never finished")
                elif not store.done.is_set():
                    problems.append(f"{path}: still loading after 25 s ({store.how})")
                    store.cancel()
                else:
                    tally["loaded"] += 1
                    if k == 0 and "ico" not in name:       # the untouched copy: every seed is 200 px wide
                        wide = 4000 if name == "a.svg" else 200      # (a small drawing is drawn enlarged)
                        assert store.width == wide, (name, store.width, store.height)
                del store
            try:
                os.remove(path)
            except OSError:
                problems.append(f"{path}: still held open afterwards")
    progress["finished"] = True


worker = threading.Thread(target=fuzz, daemon=True)
worker.start()
while worker.is_alive():
    worker.join(0.5)
    if time.perf_counter() - progress["since"] > 40:
        print(f"HUNG inside open() on {progress['case']}", flush=True)
        os._exit(1)
assert progress["finished"], "the fuzz loop stopped early (see the traceback above)"
assert not problems, problems
assert tally["loaded"] >= len(seeds), tally       # at least the untouched copy of every seed
print(f"{sum(tally.values())} damaged files from {len(seeds)} seeds: {tally}; no hang, none left unfinished")
print("ALL OK")
