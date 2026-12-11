"""jpeg_parallel.py and the JPEG strip encoder in dfv_core.dll.

A JPEG written in strips on many threads must be the file libjpeg-turbo writes
in one pass: same tables, same scan bytes (so the same pixels in every
reader), for 4:4:4, 4:2:2, 4:2:0 and grey, from 1 x 1 pixels up, with the
standard Huffman tables and with tables optimised for the picture. The native
encoder must give the same bytes at every instruction set, the plain one
included. Reading a file in runs of rows must give the pixels of a whole-file
decode, for this module's files and other programs' alike. Files whose
restart markers are not where the header says, headers cut short or lying
about the size, and files made of markers are left to an ordinary decoder
without an exception and without memory being taken for them; damage inside
a restart interval, which no marker shows, is reported as a warning where it
can be told at all (a JPEG has no checksums): whatever libjpeg would warn
about, which is most damage of dozens of bytes and about one flipped bit in five.
Run on its own:  .venv\\Scripts\\python.exe tests\\test_native_jpeg.py
"""
import atexit
import io
import os
import shutil
import struct
import subprocess
import sys
import tempfile
import threading
import time

REPO = os.environ.get("DFV_ENGINE") or os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, REPO)

import imagecodecs                    # noqa: E402
import numpy as np                    # noqa: E402
import pyvips                         # noqa: E402
from PIL import Image, ImageCms, ImageFile   # noqa: E402

import formats                        # noqa: E402
import native                         # noqa: E402
import jpeg_parallel as jp            # noqa: E402

assert native.available, f"dfv_core.dll did not load ({native.why_unavailable}); build it with native\\build.ps1"
assert native.extras and jp.native_available(), "dfv_core.dll is older than native.py: build it with native\\build.ps1"

ImageFile.MAXBLOCK = 64 << 20       # lets Pillow write optimised JPEGs that barely compress
TMP = tempfile.mkdtemp(prefix="dfv-native-jpeg-")
atexit.register(shutil.rmtree, TMP, True)
started = time.perf_counter()
rng = np.random.default_rng(11)
LEVELS = [level for level in (native.SSE2, native.SSE41, native.AVX2) if level <= native.cpu_level()]
NAMES = {native.SSE2: "SSE2", native.SSE41: "SSE4.1", native.AVX2: "AVX2"}
SAMPLING = {"444": (1, 1), "422": (2, 1), "420": (2, 2), "grey": (1, 1)}
PIL_SS = {"444": 0, "422": 1, "420": 2}
checks = 0


def tmp(name):
    return os.path.join(TMP, name)


def raises(kind, work, *args, **kw):
    try:
        work(*args, **kw)
    except kind as exc:
        return exc
    raise AssertionError(f"{getattr(work, '__name__', work)} did not raise {kind.__name__}")


def ok(condition, what):
    global checks
    assert condition, what
    checks += 1


def scene(h, w, seed=5):
    """Something like a photograph: soft shapes, hard edges, saturated patches, grain and
    a stretch of pure noise, so coefficients of every size and every Huffman symbol turn up."""
    r = np.random.default_rng(seed)
    yy, xx = np.mgrid[:h, :w].astype(np.float64)
    planes = [128 + 90 * np.sin(xx * 0.031 + c) * np.cos(yy * 0.023 + c * c) + 30 * np.sin((xx + yy) * 0.7) for c in range(3)]
    a = np.clip(np.dstack(planes) + r.normal(0, 6, (h, w, 3)), 0, 255).astype(np.uint8)
    a[h // 5: h // 3, w // 4: w // 2] = (255, 0, 0)
    a[h // 3: h // 2, w // 2: w * 3 // 4] = r.integers(0, 256, (h // 2 - h // 3, w * 3 // 4 - w // 2, 3), dtype=np.uint8)
    a[h * 2 // 3:, : w // 6] = 0
    a[: h // 8, w * 5 // 6:] = 255
    return a


PICTURE = scene(2200, 3100)


def crop(h, w, ss, y=300, x=500):
    a = PICTURE[y:y + h, x:x + w]
    return np.array(a[:, :, 1] if ss == "grey" else a, order="C", copy=True)


# -- what libjpeg-turbo writes ---------------------------------------------------------------

def one_pass(arr, quality, ss, optimize=False):
    """libjpeg-turbo's own encode of the whole picture, through imagecodecs."""
    if arr.ndim == 2:
        return imagecodecs.jpeg8_encode(arr, level=quality, optimize=optimize)
    return imagecodecs.jpeg8_encode(arr, level=quality, subsampling=ss, optimize=optimize)


def one_pass_with_restarts(arr, quality, ss, mcus, optimize=False):
    """The same with a restart marker every `mcus` MCUs, through Pillow."""
    bio = io.BytesIO()
    kw = {} if arr.ndim == 2 else {"subsampling": PIL_SS[ss]}
    Image.fromarray(arr).save(bio, "JPEG", quality=quality, optimize=optimize, restart_marker_blocks=mcus, **kw)
    return bio.getvalue()


def parts(b):
    """(table segments, frame header, restart interval, scan bytes) of a JPEG."""
    segs = jp._segments(b)
    tables = b"".join(bytes(b[a - 4:e]) for m, a, e in segs if m in (0xDB, 0xC4, 0xDA))
    frame = next(bytes(b[a:e]) for m, a, e in segs if m in (0xC0, 0xC1))
    dri = next((struct.unpack(">H", b[a:e])[0] for m, a, e in segs if m == 0xDD), 0)
    return tables, frame, dri, bytes(b[segs[-1][2]:])


def tables_of(ref):
    """(2, 64) quantisation and (4, 272) Huffman tables and the scan bytes of a JPEG libjpeg wrote."""
    segs = jp._segments(ref)
    quant, huffman = np.zeros((2, 64), np.uint8), np.zeros((4, 272), np.uint8)
    for marker, a, e in segs:
        d = ref[a:e]
        while d and marker == 0xDB:
            quant[d[0] & 15] = np.frombuffer(d[1:65], np.uint8)
            d = d[65:]
        while d and marker == 0xC4:
            n = sum(d[1:17])
            huffman[(d[0] & 15) * 2 + (d[0] >> 4), :16 + n] = np.frombuffer(d[1:17 + n], np.uint8)
            d = d[17 + n:]
    return quant, huffman, ref[segs[-1][2]:-2]


def pillow_pixels(b):
    return np.asarray(Image.open(io.BytesIO(b)))


def vips_pixels(b):
    im = pyvips.Image.new_from_buffer(b, "")
    return np.frombuffer(im.write_to_memory(), np.uint8).reshape(im.height, im.width, im.bands)


def same(a, b):
    a, b = np.squeeze(a), np.squeeze(b)
    return a.shape == b.shape and np.array_equal(a, b)


def strip_bytes(arr, hs, vs, quant, huffman, restart_rows=0, first_marker=0):
    out = np.empty(arr.nbytes * 7 + 65536, np.uint8)
    n = native.jpeg_strip(arr, hs, vs, quant, huffman, out, restart_rows, first_marker)
    assert n >= 0
    return out[:n].tobytes()


def optimal_tables(arr, hs, vs, quant, restart_rows=0):
    freq = np.zeros((4, 256), np.uint64)
    native.jpeg_count(arr, hs, vs, quant, freq, restart_rows)
    huffman = np.zeros((4, 272), np.uint8)
    for t in range(2 if arr.ndim == 2 else 4):
        huffman[t], _ = native.jpeg_optimal_table(freq[t])
    return huffman, freq


# -- 1. one strip: the bytes are libjpeg-turbo's, at every CPU level ----------------------------
STRIP_SIZES = [(1, 1), (1, 9), (9, 1), (7, 9), (16, 16), (15, 17), (33, 31), (24, 8), (25, 8), (8, 25), (40, 24),
               (64, 64), (479, 641), (300, 8), (8, 300), (64, 2000)]
cases = []
for (h, w), quality, ss in ((size, q, ss) for size in STRIP_SIZES for q in (30, 90, 100) for ss in SAMPLING):
    arr = crop(h, w, ss)
    quant, huffman, scan = tables_of(one_pass(arr, quality, ss))
    cases.append((f"{w}x{h} {ss} Q{quality}", arr, SAMPLING[ss], quant, huffman, scan, None))
for (h, w), quality, ss in ((size, q, ss) for size in STRIP_SIZES[::3] for q in (50, 100) for ss in SAMPLING):
    arr = crop(h, w, ss)
    quant, huffman, scan = tables_of(one_pass(arr, quality, ss, optimize=True))
    cases.append((f"{w}x{h} {ss} Q{quality} optimised", arr, SAMPLING[ss], quant, None, scan, huffman))
try:
    for level in LEVELS:
        ok(native.set_cpu_limit(level) == level, "the CPU limit took")
        for label, arr, (hs, vs), quant, huffman, scan, optimised in cases:
            if optimised is not None:
                # counted here, the tables libjpeg makes for itself come out
                huffman, _ = optimal_tables(arr, hs, vs, quant)
                ok(np.array_equal(huffman, optimised), f"{label} at {NAMES[level]}: not libjpeg's optimised tables")
            ok(strip_bytes(arr, hs, vs, quant, huffman) == scan, f"{label} at {NAMES[level]}: not libjpeg-turbo's bytes")
finally:
    native.set_cpu_limit(0)
print(f"jpeg strip: {len(cases)} strips from 1x1 up, 4:4:4 / 4:2:2 / 4:2:0 / grey, Q30 to Q100, standard and "
      f"optimised tables: libjpeg-turbo's bytes at {', '.join(NAMES[v] for v in LEVELS)}")

# -- 2. the strip functions' own promises ------------------------------------------------------
arr = crop(100, 150, "420")
quant, huffman, scan = tables_of(one_pass(arr, 85, "420"))
whole = strip_bytes(arr, 2, 2, quant, huffman)
ok(whole == scan, "one strip")
# Restart markers inside a strip: what libjpeg writes with a restart interval of one MCU row.
ref = parts(one_pass_with_restarts(arr, 85, "420", -(-150 // 16)))[3][:-2]
ok(strip_bytes(arr, 2, 2, quant, huffman, restart_rows=1) == ref, "restart markers after every MCU row")
marked = strip_bytes(arr, 2, 2, quant, huffman, restart_rows=2, first_marker=6)
numbers = [marked[i + 1] - 0xD0 for i in range(len(marked) - 1) if marked[i] == 0xFF and 0xD0 <= marked[i + 1] <= 0xD7]
ok(numbers == [6, 7, 0], f"markers count on from first_marker: {numbers}")
# Two strips with a marker between them are the picture's scan.
top, bottom = strip_bytes(arr[:48], 2, 2, quant, huffman, 1, 0), strip_bytes(arr[48:], 2, 2, quant, huffman, 1, 3)
ok(top + b"\xff\xd2" + bottom == ref, "strips joined with a restart marker are one scan")
# A crop of a bigger picture is read in place; the bytes are the copy's.
wide = PICTURE[300:400, 500:650]
ok(not wide.flags.c_contiguous and strip_bytes(wide, 2, 2, quant, huffman) == whole, "a view with rows far apart")
# Too small a buffer: -1, and nothing written past its end.
for room in (0, 1, 63, 64, 500, len(whole) - 1, len(whole)):
    sheet = np.full(room + 4096, 0xA5, np.uint8)
    n = native.jpeg_strip(arr, 2, 2, quant, huffman, sheet[:room], restart_rows=0)
    ok(n in (-1, len(whole)) and (sheet[room:] == 0xA5).all(), f"a buffer of {room} bytes: {n}")
    ok(n == -1 or sheet[:n].tobytes() == whole, "a buffer that was just big enough")
ok(native.jpeg_strip(arr, 2, 2, quant, huffman, np.empty(len(whole) + 4096, np.uint8), restart_rows=0) == len(whole),
   "a buffer with room")
out = np.empty(1 << 16, np.uint8)
freq = np.zeros((4, 256), np.uint64)
for label, work in (
        ("grey with subsampling", lambda: native.jpeg_strip(arr[:, :, 0].copy(), 2, 2, quant, huffman, out)),
        ("sampling 1x2", lambda: native.jpeg_strip(arr, 1, 2, quant, huffman, out)),
        ("sampling 4x1", lambda: native.jpeg_strip(arr, 4, 1, quant, huffman, out)),
        ("four bands", lambda: native.jpeg_strip(np.zeros((8, 8, 4), np.uint8), 1, 1, quant, huffman, out)),
        ("16-bit pixels", lambda: native.jpeg_strip(np.zeros((8, 8, 3), np.uint16), 1, 1, quant, huffman, out)),
        ("mirrored pixels", lambda: native.jpeg_strip(arr[:, ::-1], 2, 2, quant, huffman, out)),
        ("rows upside down", lambda: native.jpeg_strip(arr[::-1], 2, 2, quant, huffman, out)),
        ("no pixels", lambda: native.jpeg_strip(arr[:0], 2, 2, quant, huffman, out)),
        ("too wide", lambda: native.jpeg_strip(np.zeros((1, 65501), np.uint8), 1, 1, quant, huffman, out)),
        ("quant of the wrong shape", lambda: native.jpeg_strip(arr, 2, 2, quant[:1], huffman, out)),
        ("tables of the wrong shape", lambda: native.jpeg_strip(arr, 2, 2, quant, huffman[:, :200], out)),
        ("a table that is no prefix code", lambda: native.jpeg_strip(arr, 2, 2, quant, np.full((4, 272), 3, np.uint8), out)),
        ("a negative restart interval", lambda: native.jpeg_strip(arr, 2, 2, quant, huffman, out, restart_rows=-1)),
        ("out read-only", lambda: native.jpeg_strip(arr, 2, 2, quant, huffman, np.frombuffer(bytes(4096), np.uint8))),
        ("out of the wrong type", lambda: native.jpeg_strip(arr, 2, 2, quant, huffman, bytearray(4096))),
        ("counters of the wrong type", lambda: native.jpeg_count(arr, 2, 2, quant, np.zeros((4, 256), np.uint32))),
        ("counters of the wrong shape", lambda: native.jpeg_count(arr, 2, 2, quant, np.zeros(1024, np.uint64))),
        ("count: sampling 3x1", lambda: native.jpeg_count(arr, 3, 1, quant, freq)),
        ("table from 255 counts", lambda: native.jpeg_optimal_table(np.ones(255, np.uint64))),
        ("ensure 3", lambda: native.jpeg_optimal_table(np.ones(256, np.uint64), 3))):
    ok(raises(ValueError, work) is not None, label)
ok(not freq.any(), "a refused count added nothing")
# Counts add up over strips, and a table made from them codes every symbol counted.
native.jpeg_count(arr[:48], 2, 2, quant, freq, 1)
native.jpeg_count(arr[48:], 2, 2, quant, freq, 1)
_, counted = optimal_tables(arr, 2, 2, quant, 1)
ok(np.array_equal(freq, counted), "counting strip by strip adds up to counting the picture")
for t, ensure in ((0, 0), (1, 0), (0, 1), (1, 2)):
    table, used = native.jpeg_optimal_table(freq[t], ensure)
    coded = set(table[16:16 + used].tolist())
    ok(int(table[:16].sum()) == used and len(coded) == used and set(np.flatnonzero(freq[t]).tolist()) <= coded, "the table's symbols")
    ok(ensure == 0 or coded >= ({*range(12)} if ensure == 1 else {0x00, 0xF0, 0x11, 0xFA}), "ensured symbols have codes")
ok(native.jpeg_optimal_table(np.zeros(256, np.uint64))[1] == 0, "no counts: an empty table")
saved = native.extras
native.extras = False           # as with a DLL from before these functions
try:
    ok(raises(RuntimeError, native.jpeg_strip, arr, 2, 2, quant, huffman, out) is not None, "old DLL: jpeg_strip")
    ok(not jp.native_available(), "old DLL: jpeg_parallel sees no encoder")
    ok(jp.encode(arr, tmp("old.jpg"), 85, "420", optimize=True)["optimized"] == "no", "old DLL: standard tables")
    ok(same(pillow_pixels(open(tmp("old.jpg"), "rb").read()), pillow_pixels(one_pass(arr, 85, "420"))), "old DLL: the picture")
finally:
    native.extras = saved
print("jpeg strip: restart markers, joined strips, views, buffers too small and impossible arguments")


# -- 3. whole files: jpeg_parallel.encode against one-pass libjpeg-turbo, and reading them back --

def encode_bytes(arr, quality, ss, **kw):
    info = jp.encode(arr, tmp("t.jpg"), quality, "444" if ss == "grey" else ss, threads=kw.pop("threads", 8), **kw)
    with open(tmp("t.jpg"), "rb") as fh:
        b = fh.read()
    assert len(b) == info["bytes"], (len(b), info)
    return b, info


def full_case(label, arr, quality, ss, optimize=False, runs=(1, 3, 8)):
    arr = np.array(arr, order="C", copy=True)
    b, info = encode_bytes(arr, quality, ss, optimize=optimize)
    ref = one_pass(arr, quality, ss)
    tag = f"{label} {arr.shape[1]}x{arr.shape[0]} {ss} Q{quality} optimize={optimize} ({info['strips']} strips)"
    # (a picture of few strips is counted whole even when a sample was asked for)
    ok(info["optimized"] in ((optimize or "no"), "full" if optimize else "no"), f"{tag}: optimized is {info['optimized']!r}")
    t1, f1, d1, s1 = parts(b)
    t0, f0, _, _ = parts(ref)
    quants = b"".join(bytes(x[a:e]) for x in (b, ref) for m, a, e in jp._segments(x) if m == 0xDB)
    ok(f1 == f0 and d1 == info["restart_interval"] and quants[:len(quants) // 2] == quants[len(quants) // 2:],
       f"{tag}: frame header and quantisation tables are not the one-pass encode's")
    ok(optimize or t1 == t0, f"{tag}: the standard tables are not the one-pass encode's")
    if info["optimized"] != "sample":
        # the scan, byte for byte, is libjpeg-turbo's own with the same restart interval
        t2, _, d2, s2 = parts(one_pass_with_restarts(arr, quality, ss, info["restart_interval"], optimize=bool(optimize)))
        ok(s1 == s2 and t1 == t2 and d1 == d2, f"{tag}: not the bytes of a one-pass libjpeg-turbo encode")
    want = imagecodecs.jpeg8_decode(ref)
    for name, pixels in (("Pillow", pillow_pixels), ("libvips", vips_pixels), ("libjpeg-turbo", imagecodecs.jpeg8_decode)):
        ok(same(pixels(b), pixels(ref)), f"{tag}: {name} sees other pixels than in a one-pass encode")
    plan = jp.read_plan(b)
    if not info["restart_interval"]:
        ok(plan is None and d1 == 0, f"{tag}: one strip is a plain JPEG without restart markers")
        return b
    ok(plan is not None and jp.locate(plan, b), f"{tag}: read_plan and locate take the file")
    ok((plan["width"], plan["height"], plan["bands"], plan["subsampling"]) ==
       (arr.shape[1], arr.shape[0], 1 if arr.ndim == 2 else 3, "444" if ss == "grey" else ss), f"{tag}: the plan")
    want = np.atleast_3d(want)
    want = np.repeat(want, 3, 2) if want.shape[2] == 1 else want
    for count in runs:
        step = plan["seg_h"] * count
        got = np.zeros_like(want)
        for y0 in range(0, plan["height"], step):
            jp.decode_rows(plan, b, y0, min(plan["height"], y0 + step), got[y0:y0 + step])
        ok(same(got, want), f"{tag}: rows decoded in runs of {step} are not the whole-file decode")
    got, _ = jp.decode(tmp("t.jpg"), threads=8)
    ok(same(got, want), f"{tag}: decode() on 8 threads is not the whole-file decode")
    return b


for ss in SAMPLING:
    for quality, optimize in ((90, False), (100, False), (50, "full"), (90, "sample"), (100, "full")):
        full_case("photo", crop(1501, 1999, ss), quality, ss, optimize)
full_case("photo", crop(2200, 3100, "444", 0, 0), 95, "444", "sample")
full_case("photo", crop(2200, 3100, "420", 0, 0), 90, "420", False)
saved = jp._STRIP_BYTES
try:
    jp._STRIP_BYTES = 1         # strips of one MCU row, so small pictures have many
    for h, w in ((1, 1), (1, 9), (9, 1), (8, 8), (7, 7), (16, 16), (33, 17), (17, 33), (300, 15), (15, 300), (768, 1), (1, 768),
                 (479, 641), (41, 25)):
        for ss in SAMPLING:
            full_case("strips of one MCU row", crop(h, w, ss), 92, ss, False)
            full_case("strips of one MCU row", crop(h, w, ss), 92, ss, "full")
    # Tables from a sample must code what the sample never saw: detail only in the strips not counted.
    jp._STRIP_BYTES, jp._SAMPLE_EVERY = 64 * 512 * 3 * 2, 2
    odd = np.zeros((1024, 512, 3), np.uint8)
    for y in range(16, 1024, 32):
        odd[y:y + 16] = rng.integers(0, 256, (16, 512, 3), dtype=np.uint8)
    for ss, quality in (("444", 60), ("420", 100)):
        full_case("symbols the sample missed", odd, quality, ss, "sample")
    # Strips bigger than their own pixels (noise coded with tables made from black strips)
    # overflow the first output buffer and are encoded again with more room.
    jp._STRIP_BYTES, jp._SAMPLE_EVERY = 1 << 18, 2
    rows = (jp._STRIP_BYTES // (512 * 3 * 8)) * 8
    grow = np.zeros((rows * 8, 512, 3), np.uint8)
    for n in range(1, 8, 2):
        grow[n * rows:(n + 1) * rows] = rng.integers(0, 256, (rows, 512, 3), dtype=np.uint8)
    big = full_case("strips that grow", grow, 100, "444", "sample")
    ok(len(big) > 4 * (rows * 512 * 3 + (64 << 10)), "the growing strips did not outgrow their first buffer")
finally:
    jp._STRIP_BYTES, jp._SAMPLE_EVERY = saved, 8
# The hardest pixels: the largest coefficients there are, files bigger than their pixels.
noise = rng.integers(0, 256, (240, 400, 3), dtype=np.uint8)
board = np.zeros((240, 400, 3), np.uint8)
board[::2, ::2] = board[1::2, 1::2] = 255
stripes = np.zeros((240, 400, 3), np.uint8)
stripes[:, ::2, 0] = stripes[::2, :, 2] = 255
for name, img in (("noise", noise), ("checkerboard", board), ("stripes", stripes), ("white", np.full((64, 64, 3), 255, np.uint8)),
                  ("black", np.zeros((64, 64, 3), np.uint8))):
    for ss in ("444", "420"):
        for quality in (1, 100):
            full_case(f"extreme: {name}", img, quality, ss, "full")
# The size limit: libjpeg and everything built on it stop at 65,500 px.
for h, w in ((65500, 16), (16, 65500)):
    for ss in ("444", "420"):
        long_one = np.ascontiguousarray(np.resize(PICTURE[:16, :3000], (h, w, 3)))
        full_case("the longest side", long_one, 90, ss, "full", runs=(50,))
for h, w in ((8, 65501), (65501, 8)):
    ok("65,500" in str(raises(ValueError, jp.encode, np.zeros((h, w, 3), np.uint8), tmp("t.jpg"))), "over the limit")
print(f"jpeg encode: 4:4:4 / 4:2:2 / 4:2:0 / grey, 1x1 to 3100x2200 and 65,500 px long, standard and optimised: "
      f"the bytes of a one-pass libjpeg-turbo encode; Pillow, libvips and row-by-row decoding agree ({checks} checks so far)")

# -- 4. the same file whatever the threads, the layout in memory and the CPU level -------------------
view = PICTURE[101:1690, 37:2001]           # a crop out of a bigger picture: rows far apart
for optimize in (False, "sample", "full"):
    first, _ = encode_bytes(view, 95, "420", optimize=optimize)
    ok(first == encode_bytes(np.ascontiguousarray(view), 95, "420", optimize=optimize)[0], "a crop is encoded like its copy")
    for threads in (1, 3, 32):
        ok(first == encode_bytes(view, 95, "420", optimize=optimize, threads=threads)[0], f"{threads} threads: other bytes")
    flipped, _ = encode_bytes(view[:, :, ::-1], 95, "420", optimize=optimize)     # not side by side: copied strip by strip
    ok(flipped == encode_bytes(np.ascontiguousarray(view[:, :, ::-1]), 95, "420", optimize=optimize)[0] and flipped != first,
       "pixels that are not side by side")
    if optimize:
        try:
            for level in LEVELS:
                native.set_cpu_limit(level)
                ok(first == encode_bytes(view, 95, "420", optimize=optimize)[0], f"other bytes at {NAMES[level]}")
        finally:
            native.set_cpu_limit(0)
print(f"jpeg encode: the same file on 1 to 32 threads, from a crop or a copy, at {', '.join(NAMES[v] for v in LEVELS)}")

# -- 5. colour profile and resolution ------------------------------------------------------------
srgb = ImageCms.ImageCmsProfile(ImageCms.createProfile("sRGB")).tobytes()


def padded(n):      # a profile of n bytes: sRGB with its size field raised and padding behind
    return struct.pack(">I", n) + srgb[4:] + bytes(rng.integers(0, 256, n - len(srgb), dtype=np.uint8))


arr = crop(800, 1000, "444")       # two strips, so the file has restart markers and a plan
plain = imagecodecs.jpeg8_decode(one_pass(arr, 90, "444"))
for label, icc in (("no profile", None), ("sRGB", srgb), ("65,519 bytes (one segment exactly)", padded(65519)),
                   ("65,520 bytes (two segments)", padded(65520)), ("700 KB", padded(700_000))):
    for ppi, optimize in ((None, False), (300, "sample"), (72.4, False)):
        b, info = encode_bytes(arr, 90, "444", icc=icc, ppi=ppi, optimize=optimize)
        tag = f"metadata [{label}, {ppi} ppi]"
        segs = jp._segments(b)
        app2 = [bytes(b[a:e]) for m, a, e in segs if m == 0xE2]
        count = 0 if icc is None else -(-len(icc) // 65519)
        ok(len(app2) == count and all(len(s) <= 65533 and s[12] == i + 1 and s[13] == count for i, s in enumerate(app2)),
           f"{tag}: {count} numbered APP2 segments")
        pil = Image.open(io.BytesIO(b))
        vi = pyvips.Image.new_from_buffer(b, "")
        ok(pil.info.get("icc_profile") == icc, f"{tag}: Pillow reads the profile back")
        ok((vi.get("icc-profile-data") if vi.get_typeof("icc-profile-data") else None) == icc, f"{tag}: libvips reads the profile back")
        plan = jp.read_plan(b)
        # The resolution goes into an Exif block, fractions and all, as libvips writes it.
        ok(plan["icc"] == icc and plan["ppi"] == ppi and plan["orientation"] == 1, f"{tag}: read_plan reads them back")
        if ppi:
            ok(abs(pil.info.get("dpi")[0] - ppi) < 0.001 and abs(vi.xres * 25.4 - ppi) < 0.01, f"{tag}: Pillow and libvips see the resolution")
            ok(pil.getexif().get(0x0112) == 1 and not any(m == 0xE0 for m, _, _ in segs), f"{tag}: Exif says upright; no JFIF")
        else:
            ok(pil.info.get("dpi") is None and not any(m == 0xE1 for m, _, _ in segs), f"{tag}: no resolution is claimed")
        ok(same(imagecodecs.jpeg8_decode(b), plain), f"{tag}: pixels as without")
ok("too big" in str(raises(ValueError, jp.encode, arr, tmp("t.jpg"), icc=bytes(17 << 20))), "a profile over 16 MB")
print("jpeg encode: colour profiles of one and many segments and the resolution come back in Pillow, libvips and read_plan")

# -- 6. other programs' JPEGs ----------------------------------------------------------------------
arr = crop(1111, 1777, "444", 200, 300)


def pil_save(a, **kw):
    bio = io.BytesIO()
    Image.fromarray(a).save(bio, "JPEG", **kw)
    return bio.getvalue()


def vips_save(a, **kw):
    return pyvips.Image.new_from_memory(a, a.shape[1], a.shape[0], 3, "uchar").jpegsave_buffer(**kw)


cmyk = io.BytesIO()
Image.fromarray(arr).convert("CMYK").save(cmyk, "JPEG", restart_marker_rows=1)
foreign = [
    ("Pillow, restart every MCU row, 4:4:4", pil_save(arr, quality=85, subsampling=0, restart_marker_rows=1), True),
    ("Pillow, restart every MCU row, 4:2:0", pil_save(arr, quality=85, subsampling=2, restart_marker_rows=1), True),
    ("Pillow, restart every 3 MCU rows, 4:2:2", pil_save(arr, quality=85, subsampling=1, restart_marker_rows=3), True),
    ("Pillow, restart every MCU row, optimised", pil_save(arr, quality=85, subsampling=2, restart_marker_rows=1, optimize=True), True),
    ("Pillow, restart every 37 MCUs of 223 a row", pil_save(arr, quality=85, subsampling=0, restart_marker_blocks=37), None),
    ("Pillow, restart every 4 MCUs of 112 a row", pil_save(arr, quality=85, subsampling=2, restart_marker_blocks=4), True),
    ("Pillow, restart every 32 MCUs of 112 a row", pil_save(arr, quality=85, subsampling=2, restart_marker_blocks=32), True),
    ("Pillow, grey, restart every 2 MCU rows", pil_save(arr[:, :, 1].copy(), quality=85, restart_marker_rows=2), True),
    ("libvips, restart interval, 4:2:0", vips_save(arr, Q=88, restart_interval=112, subsample_mode="on"), True),
    ("libvips, optimised, restart interval", vips_save(arr, Q=99, restart_interval=223, optimize_coding=True, subsample_mode="off"), True),
    ("Pillow, progressive with restarts", pil_save(arr, quality=85, progressive=True, restart_marker_rows=1), False),
    ("Pillow, no restart markers", pil_save(arr, quality=85), False),
    ("libvips, no restart markers", vips_save(arr, Q=85), False),
    ("Pillow, CMYK with restarts", cmyk.getvalue(), False),
    ("a PNG", imagecodecs.png_encode(arr[:64, :64]), False),
    ("nothing", b"", False),
]
for label, b, expect in foreign:
    plan = jp.read_plan(b)
    if plan is None:
        ok(not expect, f"foreign [{label}]: no plan")
        with open(tmp("f.jpg"), "wb") as fh:
            fh.write(b)
        ok(jp.decode(tmp("f.jpg")) is None, f"foreign [{label}]: decode() leaves it to an ordinary decoder")
        continue
    ok(expect is not False and jp.locate(plan, b), f"foreign [{label}]: planned and its markers found")
    want = np.atleast_3d(imagecodecs.jpeg8_decode(b))
    want = np.repeat(want, 3, 2) if want.shape[2] == 1 else want
    for runs in (1, 2, 7):
        step = plan["seg_h"] * runs
        got = np.zeros_like(want)
        for y0 in range(0, plan["height"], step):
            jp.decode_rows(plan, b, y0, min(plan["height"], y0 + step), got[y0:y0 + step])
        ok(same(got, want), f"foreign [{label}]: runs of {step} rows are not the whole-file decode")
    with open(tmp("f.jpg"), "wb") as fh:
        fh.write(b)
    for threads in (1, 8):
        got, plan2 = jp.decode(tmp("f.jpg"), threads=threads)
        ok(same(got, want), f"foreign [{label}]: decode() on {threads} threads")
b = pil_save(arr, quality=85, subsampling=2, restart_marker_rows=1)
with open(tmp("f.jpg"), "wb") as fh:
    fh.write(b + b"\xff\xd8\xff\xd0junk\xff\xd3 after the end \xff\xd9" * 50)
got = jp.decode(tmp("f.jpg"), threads=8)
ok(got is not None and same(got[0], imagecodecs.jpeg8_decode(b)), "bytes after the end of the picture are ignored")
exif = Image.Exif()
exif[0x0112] = 6
plan = jp.read_plan(pil_save(arr, quality=85, restart_marker_rows=1, exif=exif.tobytes()))
ok(plan is not None and plan["orientation"] == 6, "the EXIF orientation is reported")
cut = b[:len(b) * 2 // 3]
plan = jp.read_plan(cut)
ok(plan is not None and jp.locate(plan, cut) is False, "a file cut short: locate() says no")
with open(tmp("f.jpg"), "wb") as fh:
    fh.write(cut)
ok(jp.decode(tmp("f.jpg"), threads=4) is None, "a file cut short: decode() leaves it to an ordinary decoder")
bad = bytearray(b)
bad[b.index(b"\xff\xd3", jp._segments(b)[-1][2]) + 1] = 0xD5
plan = jp.read_plan(bytes(bad))
ok(plan is not None and jp.locate(plan, bytes(bad)) is False, "a restart marker with the wrong number: locate() says no")
print("jpeg decode: Pillow's and libvips' files with restart markers decode in runs of rows to the whole-file "
      "pixels; files without, progressive, CMYK, cut short or damaged are left to an ordinary decoder")

# -- 7. progress and cancel ------------------------------------------------------------------------
ok(jp.Cancelled is formats.Cancelled and native.Cancelled is formats.Cancelled, "one Cancelled for the whole app")
for optimize in (False, "sample", "full"):
    seen = []
    jp.encode(PICTURE, tmp("p.jpg"), 90, "420", icc=srgb, ppi=300, threads=16, optimize=optimize, on_progress=seen.append)
    ok(seen and abs(seen[-1] - 100) < 1e-9 and seen == sorted(seen) and seen[0] >= 0, f"encode progress (optimize={optimize}): {seen[:3]}")
    stop = threading.Event()
    stop.set()
    raises(formats.Cancelled, jp.encode, PICTURE, tmp("c.jpg"), 90, "444", threads=8, cancel=stop, optimize=optimize)
    # cancelled part-way, from the progress callback
    stop = threading.Event()
    seen = []
    raises(formats.Cancelled, jp.encode, PICTURE, tmp("c.jpg"), 90, "444", threads=2, cancel=stop, optimize=optimize,
           on_progress=lambda p: (seen.append(p), stop.set()))
    ok(seen and seen[-1] < 100, f"a cancel part-way stopped the encode at {seen[-1]:.0f}%")
seen = []
got, plan = jp.decode(tmp("p.jpg"), threads=16, on_progress=seen.append)
with open(tmp("p.jpg"), "rb") as fh:
    ok(same(got, vips_pixels(fh.read())), "decode() is libvips' decode of the same file")
ok(seen and seen[-1] == 100 and seen == sorted(seen), "decode progress")
ok(plan["icc"] == srgb and plan["ppi"] == 300, "decode() hands back the profile and the resolution")
stop = threading.Event()
stop.set()
raises(formats.Cancelled, jp.decode, tmp("p.jpg"), threads=8, cancel=stop)
ok(os.path.exists(tmp("p.jpg")) and open(tmp("p.jpg"), "rb").read(2) == b"\xff\xd8", "the file is not held open")
os.remove(tmp("p.jpg"))
print("jpeg: progress rises to 100; cancel raises formats.Cancelled before and during the work")

# -- 8. without the DLL, and without native.py ------------------------------------------------------
probe = ("import sys; sys.path.insert(0, sys.argv[1]); import numpy as np, imagecodecs, jpeg_parallel as jp\n"
         "a = (np.arange(200 * 300 * 3) * 7 % 251).astype(np.uint8).reshape(200, 300, 3)\n"
         "jp._STRIP_BYTES = 1\n"
         "info = jp.encode(a, sys.argv[2], 90, '420', optimize=True)\n"
         "same = np.array_equal(imagecodecs.jpeg8_decode(open(sys.argv[2], 'rb').read()),\n"
         "                      imagecodecs.jpeg8_decode(imagecodecs.jpeg8_encode(a, level=90, subsampling='420')))\n"
         "got = jp.decode(sys.argv[2])\n"
         "print(jp.native_available(), info['optimized'], info['strips'], same, got is not None and got[0].shape)")
for name, files in (("no DLL", ("jpeg_parallel.py", "native.py")), ("no native.py", ("jpeg_parallel.py",))):
    folder = tmp(name.replace(" ", "-"))
    os.makedirs(folder)
    for file in files:
        shutil.copy(os.path.join(REPO, file), folder)
    run = subprocess.run([sys.executable, "-c", probe, folder, os.path.join(folder, "t.jpg")],
                         capture_output=True, text=True, cwd=folder)
    ok(run.returncode == 0, f"{name}: {run.stderr}")
    ok(run.stdout.split() == ["False", "no", "13", "True", "(200,", "300,", "3)"], f"{name}: {run.stdout!r}")
print("jpeg: without dfv_core.dll (or without native.py) files are written with the standard tables and read back")

# -- 9. what the reviews of DLL 2.1 found ------------------------------------------------------------
import re                             # noqa: E402
import tracemalloc                    # noqa: E402

assert native.checks and jp.can_check(), "dfv_core.dll is older than native.py: build it with native\\build.ps1"
pic = scene(480, 640, 3)
base = pil_save(pic, quality=85, subsampling=2, restart_marker_rows=1)
segs = jp._segments(base)
ok(jp.read_plan(base) is not None, "the picture the broken headers are made from has a plan")


def resized(b, index, keep):
    """The file with segment `index` cut down to its first `keep` payload bytes."""
    marker, a, e = jp._segments(b)[index]
    return b[:a - 4] + bytes((0xFF, marker)) + struct.pack(">H", 2 + keep) + b[a:a + keep] + b[e:]


def no_plan(b, what):
    """read_plan and decode say "not this way" (and raise nothing)."""
    ok(jp.read_plan(b) is None, f"{what}: read_plan(bytes) should be None")
    with open(tmp("h.jpg"), "wb") as fh:
        fh.write(b)
    ok(jp.read_plan(tmp("h.jpg")) is None, f"{what}: read_plan(path) should be None")
    ok(jp.decode(tmp("h.jpg")) is None, f"{what}: decode() should be None")


# A header whose segments are too short for what they must hold: no plan, no exception.
dri = next(i for i, (m, a, e) in enumerate(segs) if m == 0xDD)
no_plan(resized(base, dri, 0), "a DRI segment with nothing in it")
no_plan(resized(base, dri, 1), "a DRI segment of one byte")
no_plan(resized(base, len(segs) - 1, 0), "a scan header with nothing in it")
short = bytearray(base)
short[segs[-1][1] - 2:segs[-1][1]] = b"\x00\x02"
no_plan(bytes(short), "a scan header whose length says 2")
tried = 0
for index, (marker, a, e) in enumerate(segs):
    for keep in range(e - a):
        if e - a > 80 and 12 < keep < e - a - 3:
            continue            # (tables: their ends are enough)
        b = resized(base, index, keep)
        plan = jp.read_plan(b)              # whatever it answers, it answers
        ok(plan is None or isinstance(plan, dict), "read_plan answers")
        if plan is not None:
            jp.locate(plan, b)
        tried += 1
for cut in range(0, segs[-1][2] + 3):
    jp.read_plan(base[:cut])
    tried += 1
ok(tried > 500, f"{tried} cut headers")

# A header that claims a picture the file is far too short for: nothing is set aside for it.
lie = bytearray(resized(base, dri, 2))
frame = next(a for m, a, e in segs if m in (0xC0, 0xC1))
lie[frame + 1:frame + 5] = struct.pack(">HH", 64000, 64000)
at = segs[dri][1]
lie[at:at + 2] = struct.pack(">H", 4000)                # a marker after every MCU row
plan = jp.read_plan(bytes(lie[:segs[-1][2]]))
ok(plan is not None and (plan["width"], plan["height"], plan["intervals"]) == (64000, 64000, 4000), "the lying header is read")
markers = b"".join(bytes((0xFF, 0xD0 + n % 8)) for n in range(plan["intervals"] - 1))
liar = bytes(lie[:segs[-1][2]]) + markers + b"\xff\xd9"
ok(len(liar) < 10000 and jp.locate(plan, liar) is False, "restart markers and nothing else for 12 GB of pixels: locate() says no")
with open(tmp("lie.jpg"), "wb") as fh:
    fh.write(liar)
tracemalloc.start()
t0 = time.perf_counter()
ok(jp.decode(tmp("lie.jpg"), threads=8) is None, "... and decode() leaves it to an ordinary decoder")
peak = tracemalloc.get_traced_memory()[1]
tracemalloc.stop()
ok(peak < 32 << 20 and time.perf_counter() - t0 < 5, f"... without taking memory for it ({peak >> 20} MB)")
# The flattest picture there is, with tables made for it, is as short as a real file gets: still taken.
flat = np.full((1024, 1024, 3), 128, np.uint8)
for label, b in (("Pillow, optimised 4:2:0", pil_save(flat, quality=85, subsampling=2, optimize=True, restart_marker_rows=1)),
                 ("Pillow, optimised grey", pil_save(flat[:, :, 0].copy(), quality=85, optimize=True, restart_marker_rows=1)),
                 ("this module, optimize='full'", None)):
    if b is None:
        jp.encode(flat, tmp("flat.jpg"), 85, "420", threads=4, optimize="full")
    else:
        with open(tmp("flat.jpg"), "wb") as fh:
            fh.write(b)
    with open(tmp("flat.jpg"), "rb") as fh:
        b = fh.read()
    plan = jp.read_plan(b)
    ok(plan is not None and jp.locate(plan, b) is True, f"a flat picture ({label}, {len(b)} bytes) is still taken")
    got = jp.decode(tmp("flat.jpg"), threads=4)
    ok(got is not None and same(got[0], np.atleast_3d(imagecodecs.jpeg8_decode(b, outcolorspace="RGB"))) and got[1]["warning"] is None,
       f"a flat picture ({label}) decodes")


# locate(): a file made of markers costs no more memory than a real one, and the two ways
# of searching a chunk (few 0xFF bytes: by position; many: by masks) find the same markers.
def markers_by_hand(b, first):
    """(positions of the restart markers before the scan's end, their numbers, the end)."""
    marks, numbers = [], []
    for m in re.finditer(rb"\xff[^\x00\xff]", b[first:], re.S):
        if b[first + m.start() + 1] & 0xF8 != 0xD0:
            return marks, numbers, first + m.start()
        marks.append(first + m.start())
        numbers.append(b[first + m.start() + 1])
    return marks, numbers, -1


plan0 = jp.read_plan(base)
first = plan0["_scan"]
r = np.random.default_rng(4)
old_chunk = jp._SCAN_CHUNK
try:
    for chunk_size in (1 << 12, 4097, 1 << 16):
        jp._SCAN_CHUNK = chunk_size
        for kind in ("sparse", "stuffed", "mixed", "fill"):
            for count in (2, 9, 200):
                body = bytearray()
                for n in range(count):
                    size = int(r.integers(1, 3000))
                    part = r.integers(0, 255, size, np.uint8).tobytes()     # no 0xFF in it
                    if kind == "stuffed" or (kind == "mixed" and n % 2):
                        part = b"\xff\x00" * (size // 2 + 1)
                    if kind == "fill" and n % 3 == 0:
                        part += b"\xff" * int(r.integers(1, 40))            # fill bytes before a marker
                    body += part + (bytes((0xFF, 0xD0 + n % 8)) if n < count - 1 else b"\xff\xd9")
                b = base[:first] + bytes(body) + b"\xff\xd3 after the end \xff\xd0"
                marks, numbers, end = markers_by_hand(b, first)
                ok(len(marks) == count - 1 and b[end + 1] == 0xD9, "the reference finds the markers that were put in")
                for pool_size in (None, 4):
                    plan = dict(plan0, intervals=count, _blocks=1, _starts=None, _ends=None)
                    pool = jp.ThreadPoolExecutor(pool_size) if pool_size else None
                    try:
                        found = jp.locate(plan, b, pool)
                    finally:
                        if pool is not None:
                            pool.shutdown()
                    ok(found is True and plan["_starts"].tolist() == [first] + [m + 2 for m in marks]
                       and plan["_ends"].tolist() == marks + [end],
                       f"locate() on {kind} data, {count} intervals, chunks of {chunk_size}")
                    for wrong in (count - 1, count + 1):
                        plan = dict(plan0, intervals=wrong, _blocks=1, _starts=None, _ends=None)
                        ok(wrong < 2 or jp.locate(plan, b) is False, f"{kind}: {count} intervals are not {wrong}")
finally:
    jp._SCAN_CHUNK = old_chunk
dense = base[:first] + b"".join(bytes((0xFF, 0xD0 + n % 8)) for n in range(8)) * (40 << 20 >> 4)
plan = jp.read_plan(base)
for pool_size in (None, 8):
    pool = jp.ThreadPoolExecutor(pool_size) if pool_size else None
    tracemalloc.start()
    t0 = time.perf_counter()
    try:
        found = jp.locate(plan, dense, pool)
    finally:
        if pool is not None:
            pool.shutdown()
    peak = tracemalloc.get_traced_memory()[1]
    tracemalloc.stop()
    ok(found is False, "40 MB of restart markers: locate() says no")
    ok(peak < (24 << 20) * (pool_size or 1), f"... using {peak >> 20} MB at most, not many times the file ({pool_size or 1} threads)")
    ok(time.perf_counter() - t0 < 5, "... and soon")
del dense

# Damage between two restart markers: the layout is whole and libjpeg-turbo draws it without a
# word; the check of the intervals reports it.
files = [("Pillow 4:2:0", base),
         ("Pillow grey", pil_save(pic[:, :, 1].copy(), quality=90, restart_marker_rows=2)),
         ("Pillow 4:4:4, a marker every 7 MCUs", pil_save(pic, quality=92, subsampling=0, restart_marker_blocks=7)),
         ("libvips optimised", vips_save(pic, Q=88, restart_interval=40, optimize_coding=True, subsample_mode="on"))]
old_strip = jp._STRIP_BYTES
jp._STRIP_BYTES = 200_000               # several strips, so that the libjpeg encoder's file has markers too
try:
    for optimize in (False, "full"):
        for ss in ("444", "422", "420"):
            jp.encode(pic, tmp("d.jpg"), 88, ss, threads=4, optimize=optimize)
            with open(tmp("d.jpg"), "rb") as fh:
                files.append((f"this module {ss} optimize={optimize}", fh.read()))
finally:
    jp._STRIP_BYTES = old_strip
r = np.random.default_rng(9)
seen, tried, known = {0: 0, 64: 0}, {0: 0, 64: 0}, {0: 0, 64: 0}
for label, b in files:
    with open(tmp("d.jpg"), "wb") as fh:
        fh.write(b)
    got, plan = jp.decode(tmp("d.jpg"), threads=4)
    ok(plan["warning"] is None, f"{label}: an undamaged file has no warning")
    ok(jp.locate(plan, b) and not any(jp.decode_rows(plan, b, y, min(plan["height"], y + plan["seg_h"]),
                                                     np.empty((min(plan["height"], y + plan["seg_h"]) - y, plan["width"], 3), np.uint8))
                                      for y in range(0, plan["height"], plan["seg_h"])),
       f"{label}: no run of rows is reported damaged")
    scan0, scan1 = plan["_scan"], int(plan["_ends"][-1])
    ok(native.jpeg_check(plan["_head"], b[scan0:scan1], plan["restart_interval"], plan["_mcus"]) == 0, f"{label}: the whole scan checks out")
    for size in (0, 64):                # one flipped bit; 64 bytes overwritten
        for _ in range(30):
            at = int(r.integers(scan0 + 1, scan1 - 66))
            bad = bytearray(b)
            if size:
                bad[at:at + size] = r.integers(0, 255, size, np.uint8).tobytes()
            else:
                bad[at] ^= 1 << int(r.integers(0, 8))
            if 0xFF in b[at - 1:at + size + 1] or 0xFF in bad[at:at + size + 1]:
                continue                # (that would touch a marker: locate() has those)
            with open(tmp("d.jpg"), "wb") as fh:
                fh.write(bad)
            result = jp.decode(tmp("d.jpg"), threads=4)
            ok(result is not None, f"{label}: damage inside an interval leaves the markers whole")
            ok(result[1]["warning"] in (None, jp.DAMAGED), "the warning is the sentence or None")
            ok(jp.decode(tmp("d.jpg"), threads=4, check=False)[1]["warning"] is None, "check=False does not look")
            intervals = native.jpeg_check(plan["_head"], bytes(bad[scan0:scan1]), plan["restart_interval"], plan["_mcus"])
            ok((intervals > 0) == (result[1]["warning"] is not None), f"{label}: decode() and jpeg_check agree")
            ok(intervals <= (2 if size else 1), f"{label}: damage in one place is not {intervals} damaged intervals")
            try:        # what libjpeg itself knows to be damaged is always reported
                im = pyvips.Image.new_from_buffer(bytes(bad), "", fail_on="warning")
                im.write_to_memory()
            except pyvips.Error:
                ok(intervals > 0, f"{label}: libjpeg warns about damage at byte {at} that the check missed")
                known[size] += 1
            tried[size] += 1
            seen[size] += intervals > 0
noticed = (f"{seen[0]} of {tried[0]} flipped bits and {seen[64]} of {tried[64]} runs of 64 bytes; "
           f"libjpeg itself warns about {known[0]} and {known[64]} of them")
ok(seen[0] * 10 >= tried[0] and seen[64] * 10 >= tried[64] * 7, f"too little damage was noticed: {noticed}")
raises(ValueError, native.jpeg_check, b"\xff\xd8\xff\xd9", b"", 1, 1)
raises(ValueError, native.jpeg_check, plan["_head"], b"", 0, 1)
raises(ValueError, native.jpeg_check, plan["_head"], np.zeros((4, 4), np.uint8), 1, 1)
ok(native.jpeg_check(plan["_head"], b"", 5, 0) == 0 and native.jpeg_check(plan["_head"], b"", 5, 11) == 3, "no data: every interval is missing")

# A table segment that has gone missing: libjpeg-turbo then draws with the standard table (that
# is how it reads Motion JPEG, which brings none), and so the check reads with it. A file made
# with the standard tables is whole without its table segments; one made with tables of its own
# is drawn wrong, libjpeg warns, and so does decode().


def without(b, drop):
    """The file without the table segments whose (class, number) bytes are in `drop`."""
    out, at = bytearray(), 0
    for marker, a, e in jp._segments(b):
        if marker == 0xC4:
            out += b[at:a - 4]
            d, kept = b[a:e], b""
            while d:
                n = 17 + sum(d[1:17])
                if d[0] not in drop:
                    kept += d[:n]
                d = d[n:]
            if kept:
                out += bytes((0xFF, 0xC4)) + struct.pack(">H", 2 + len(kept)) + kept
            at = e
    return bytes(out + b[at:])


def codes_of(b):
    """{(class, number): {value: bits}} of a file's Huffman tables."""
    found = {}
    for marker, a, e in jp._segments(b):
        d = b[a:e]
        while d and marker == 0xC4:
            counts, n = d[1:17], sum(d[1:17])
            code, k, table = 0, 0, {}
            for length in range(1, 17):
                for _ in range(counts[length - 1]):
                    table[d[17 + k]] = format(code, f"0{length}b")
                    code, k = code + 1, k + 1
                code <<= 1
            found[(d[0] >> 4, d[0] & 15)] = table
            d = d[17 + n:]
    return found


def packed(bits):
    """Bits as scan bytes: padded with ones, a zero after every 0xFF."""
    bits += "1" * (-len(bits) % 8)
    raw = int(bits, 2).to_bytes(len(bits) // 8, "big")
    return raw.replace(b"\xff", b"\xff\x00")


std = pil_save(pic, quality=85, subsampling=2, restart_marker_rows=1)
own = pil_save(pic, quality=85, subsampling=2, restart_marker_rows=1, optimize=True)
std_codes = codes_of(std)
ok(sorted(std_codes) == [(0, 0), (0, 1), (1, 0), (1, 1)] and [len(std_codes[k]) for k in sorted(std_codes)] == [12, 12, 162, 162],
   "Pillow writes the four standard tables")
whole = imagecodecs.jpeg8_decode(std, outcolorspace="RGB")
for drop, what in (((0x00, 0x01, 0x10, 0x11), "all four"), ((0x10,), "one"), ((0x01, 0x11), "two")):
    b = without(std, drop)
    ok(len(b) < len(std), "table segments were taken out")
    with open(tmp("m.jpg"), "wb") as fh:
        fh.write(b)
    got = jp.decode(tmp("m.jpg"))
    ok(got is not None and same(got[0], whole) and got[1]["warning"] is None,
       f"a file with the standard tables, {what} of them left out: the same picture and no warning")
for drop in ((0x00,), (0x10,), (0x01,), (0x11,), (0x00, 0x10, 0x01, 0x11)):
    b = without(own, drop)
    with open(tmp("m.jpg"), "wb") as fh:
        fh.write(b)
    try:
        pyvips.Image.new_from_buffer(b, "", fail_on="warning").copy_memory()
        warned = False
    except pyvips.Error:
        warned = True
    got = jp.decode(tmp("m.jpg"))
    ok(warned and got is not None and got[1]["warning"] == jp.DAMAGED,
       f"a file with its own tables that has lost {len(drop)} of them: libjpeg warns ({warned}) and so does decode()")
# Every code of the standard tables, one at a time, is read as Pillow's tables have it: a grey
# header without tables, the scan pointed at tables 0 and then at tables 1, and intervals of
# one block each: a DC difference of every size, then every AC value in a block of its own.
for number in (0, 1):
    dc, ac = std_codes[(0, number)], std_codes[(1, number)]
    grey = (b"\xff\xd8" + b"\xff\xc0" + struct.pack(">HBHHB3B", 11, 8, 8, 8, 1, 1, 0x11, 0)
            + b"\xff\xdd" + struct.pack(">HH", 4, 1) + b"\xff\xda" + struct.pack(">HB2B3B", 8, 1, 1, number * 17, 0, 63, 0))
    blocks = [dc[size] + "0" * size + ac[0x00] for size in range(12)]
    for value in sorted(ac):
        run, size = value >> 4, value & 15
        blocks.append(dc[0] + ac[value] + "0" * size + (ac[0x00] if value else ""))
    data = b"".join(packed(bits) + bytes((0xFF, 0xD0 + i % 8)) for i, bits in enumerate(blocks))[:-2]
    ok(native.jpeg_check(grey, data, 1, len(blocks)) == 0, f"the standard tables {number} are Pillow's, code for code")
    # (and the test can tell: with the other pair of tables hardly a block fits)
    other = grey[:-4] + bytes(((1 - number) * 17,)) + grey[-3:]
    ok(native.jpeg_check(other, data, 1, len(blocks)) > len(blocks) // 2, "the other tables do not fit these codes")

# encode(): a file that could not be finished is not left behind.
for optimize in (False, "sample", "full"):
    path = tmp("gone.jpg")
    stop = threading.Event()
    stop.set()
    raises(formats.Cancelled, jp.encode, PICTURE, path, 90, "444", threads=8, cancel=stop, optimize=optimize)
    ok(not os.path.exists(path), f"cancelled before the start (optimize={optimize}): no file is left")
    stop = threading.Event()
    raises(formats.Cancelled, jp.encode, PICTURE, path, 90, "420", threads=4, cancel=stop, optimize=optimize,
           on_progress=lambda p: p >= 50 and stop.set())
    ok(not os.path.exists(path), f"cancelled half-way (optimize={optimize}): no file is left")

    def fails(p):
        if p >= 30:
            raise ZeroDivisionError("from the progress callback")

    raises(ZeroDivisionError, jp.encode, PICTURE, path, 90, "420", threads=4, optimize=optimize, on_progress=fails)
    ok(not os.path.exists(path), f"an error in the callback (optimize={optimize}): no file is left")
    info = jp.encode(PICTURE[:300, :400], path, 90, "420", threads=4, optimize=optimize)
    ok(os.path.getsize(path) == info["bytes"], "a finished file stays")
    os.remove(path)
missing = os.path.join(TMP, "no such folder", "x.jpg")
raises(OSError, jp.encode, PICTURE[:64, :64], missing)
ok(not os.path.exists(os.path.dirname(missing)), "a file that could not be created: nothing is made or removed")

# jpeg_strip(): tables without a code for a value the strip needs are refused, not written.
flat_strip, busy = np.full((64, 96, 3), 128, np.uint8), crop(64, 96, "444")
for ss, (hs, vs) in (("444", (1, 1)), ("420", (2, 2))):
    quant = tables_of(one_pass(busy, 90, ss))[0]
    flat_tables = optimal_tables(flat_strip, hs, vs, quant)[0]
    busy_tables = optimal_tables(busy, hs, vs, quant)[0]
    out = np.full(busy.nbytes * 7 + 65536, 0xA5, np.uint8)
    for level in LEVELS:
        native.set_cpu_limit(level)
        try:
            exc = raises(ValueError, native.jpeg_strip, busy, hs, vs, quant, flat_tables, out)
            ok("Huffman" in str(exc), f"the refusal says why: {exc}")
            n = native.jpeg_strip(busy, hs, vs, quant, busy_tables, out)
            ok(n > 0, "the picture's own tables still write it")
            ok(native.jpeg_strip(flat_strip, hs, vs, quant, flat_tables, out) > 0, "tables that fit are taken")
        finally:
            native.set_cpu_limit(0)
print(f"jpeg: headers cut short give no plan; a header that lies about the size and a file made of markers are "
      f"given up without memory; damage inside restart intervals is reported where it can be told ({noticed}); "
      f"a lost table segment is read as libjpeg reads it; unfinished files are deleted; tables lacking a code are refused")

print(f"test_native_jpeg: all passed in {time.perf_counter() - started:.1f} s ({checks} checks)")
