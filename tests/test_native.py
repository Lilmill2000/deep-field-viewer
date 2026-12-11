"""native.py / dfv_core.dll: every binding against numpy, Pillow and libvips.

Half-size copies must equal the definition; PNGs must open identically in
Pillow and libvips and read back through the slab reader, with damage reported
instead of shown; resizes must agree with Pillow's Lanczos and put things in
the right place; turned crops must put known points where the geometry says.
Run on its own:  .venv\\Scripts\\python.exe tests\\test_native.py
"""
import atexit
import math
import mmap
import os
import shutil
import struct
import subprocess
import sys
import tempfile
import threading
import time
import zlib
from concurrent.futures import ThreadPoolExecutor

REPO = os.environ.get("DFV_ENGINE") or os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, REPO)

import numpy as np                    # noqa: E402
import pyvips                         # noqa: E402
from PIL import Image, ImageCms       # noqa: E402

import native                         # noqa: E402

assert native.available, f"dfv_core.dll did not load ({native.why_unavailable}); build it with native\\build.ps1"

TMP = tempfile.mkdtemp(prefix="dfv-native-")
atexit.register(shutil.rmtree, TMP, True)
started = time.perf_counter()
rng = np.random.default_rng(7)
LEVELS = [level for level in (native.SSE2, native.SSE41, native.AVX2) if level <= native.cpu_level()]
NAMES = {native.SSE2: "SSE2", native.SSE41: "SSE4.1", native.AVX2: "AVX2"}


def tmp(name):
    return os.path.join(TMP, name)


def raises(kind, work, *args, **kw):
    try:
        work(*args, **kw)
    except kind as exc:
        return exc
    raise AssertionError(f"{getattr(work, '__name__', work)} did not raise {kind.__name__}")


def picture(h, w, seed=1):
    """Noise, flat colour and gradients side by side: something for every PNG filter and coder."""
    r = np.random.default_rng(seed)
    yy, xx = np.mgrid[:h, :w]
    a = np.dstack([xx * 3 % 256, (yy * 5 + xx) % 256, (xx // 7 * 30 + yy // 3 * 11) % 256]).astype(np.uint8)
    a[: h // 3] = r.integers(0, 256, (h // 3, w, 3), dtype=np.uint8)
    a[h // 3: h // 2, : w // 2] = (200, 160, 120)
    return a


def scene(h, w, seed=3):
    """Soft shapes with fine grain, away from black and white (where resizers clip differently)."""
    r = np.random.default_rng(seed)
    yy, xx = np.mgrid[:h, :w].astype(np.float64)
    planes = [128 + 60 * np.sin(xx * 0.11 + c) * np.cos(yy * 0.07) + 20 * np.sin((xx + yy) * 0.9) for c in range(3)]
    return np.clip(np.dstack(planes) + r.normal(0, 4, (h, w, 3)), 30, 225).astype(np.uint8)


def psnr(a, b):
    mse = np.mean((a.astype(np.float64) - b.astype(np.float64)) ** 2)
    return 99.0 if mse == 0 else 10 * math.log10(255 * 255 / mse)


def pillow_pixels(path):
    with Image.open(path) as im:
        assert im.mode == "RGB", im.mode
        return np.asarray(im).copy(), dict(im.info)


def vips_pixels(path):
    img = pyvips.Image.new_from_file(path, access="sequential")
    assert (img.bands, img.format) == (3, "uchar")
    return np.frombuffer(img.write_to_memory(), np.uint8).reshape(img.height, img.width, 3)


def each_level(work):
    """Run work(level name) with the DLL held to every instruction set this CPU has."""
    try:
        for level in LEVELS:
            assert native.set_cpu_limit(level) == level
            work(NAMES[level])
    finally:
        native.set_cpu_limit(0)


# -- the module itself ---------------------------------------------------------
assert native.pool_threads() >= 1
assert native.cpu_level() in NAMES
assert native.set_cpu_limit(native.SSE2) == native.SSE2 and native.cpu_level() == native.SSE2
assert native.set_cpu_limit(0) == LEVELS[-1]

# Without the DLL, or with one from before dfv_version existed, the module still
# imports and says so; the engine then keeps to its slower paths.
probe = ("import sys; sys.path.insert(0, sys.argv[1]); import native; "
         "print(native.available, native.why_unavailable)\n"
         "try:\n    native.half(None)\nexcept RuntimeError as e:\n    print('refused')")
for name, old_dll in (("missing", None), ("too old", os.path.join(os.environ["SystemRoot"], "System32", "version.dll"))):
    folder = tmp("no-dll-" + name.replace(" ", "-"))
    os.makedirs(folder)
    shutil.copy(os.path.join(REPO, "native.py"), folder)
    if old_dll:
        shutil.copy(old_dll, os.path.join(folder, "dfv_core.dll"))
    run = subprocess.run([sys.executable, "-c", probe, folder], capture_output=True, text=True, cwd=folder)
    assert run.returncode == 0, run.stderr
    assert run.stdout.startswith("False ") and "refused" in run.stdout, f"DLL {name}: {run.stdout!r}"
    assert ("AttributeError" if old_dll else "Error") in run.stdout, run.stdout

# -- half ------------------------------------------------------------------------


def half_by_definition(a):
    h, w = a.shape[0] & ~1, a.shape[1] & ~1
    s = a[0:h:2, 0:w:2].astype(np.uint16) + a[0:h:2, 1:w:2] + a[1:h:2, 0:w:2] + a[1:h:2, 1:w:2] + 2
    return (s >> 2).astype(np.uint8)


def check_half(level):
    for h, w in [(2, 2), (2, 4), (3, 5), (8, 10), (9, 11), (64, 66), (130, 258), (7, 1000)]:
        a = rng.integers(0, 256, (h, w, 3), dtype=np.uint8)
        assert (native.half(a) == half_by_definition(a)).all(), f"{level}: half of {w}x{h}"
    big = rng.integers(0, 256, (90, 120, 3), dtype=np.uint8)
    for name, view in (("a crop", big[11:71, 7:99]), ("upside down", big[::-1]), ("mirrored", big[:, ::-1]),
                       ("every other row", big[::2]), ("every other column", big[:, ::2])):
        assert (native.half(view) == half_by_definition(view)).all(), f"{level}: half of {name}"
    assert (native.half(np.full((4, 6, 3), 255, np.uint8)) == 255).all()


each_level(check_half)
assert native.half(np.zeros((1, 9, 3), np.uint8)).shape == (0, 4, 3)
assert native.half(np.zeros((6, 1, 3), np.uint8)).shape == (3, 0, 3)
raises(ValueError, native.half, np.zeros((4, 4), np.uint8))
raises(ValueError, native.half, np.zeros((4, 4, 4), np.uint8))
# A crop goes in as it is (no copy); only layouts the DLL can't walk are copied.
crop = np.zeros((40, 50, 3), np.uint8)[5:30, 10:40]
assert native._rgb8(crop) is crop and not native._rgb8(crop[::-1]) is crop
print(f"half: equals (a+b+c+d+2)>>2 at {', '.join(NAMES[v] for v in LEVELS)}")

# -- PNG: written files open identically everywhere -------------------------------------
srgb = ImageCms.ImageCmsProfile(ImageCms.createProfile("sRGB")).tobytes()
tall = picture(9000, 40, seed=5)               # three slabs at the default slab height
shapes = {"1x1": picture(1, 1), "1 wide": picture(300, 1), "1 high": picture(1, 300),
          "301x263": picture(263, 301), "three slabs": tall,
          "a crop": picture(400, 500)[37:300, 11:423], "upside down": picture(120, 90)[::-1],
          "every other column": picture(100, 200)[:, ::2]}
sizes = {}
for name, arr in shapes.items():
    for sub_only in (False, True):
        path = tmp(f"w {name} {sub_only}.png")
        wrote = native.png_write(path, arr, icc=srgb if name == "301x263" else None,
                                 ppi=300 if name == "301x263" else None, threads=4, sub_only=sub_only)
        assert wrote["bytes"] == os.path.getsize(path)
        sizes[name, sub_only] = wrote["bytes"]
        seen, info = pillow_pixels(path)
        assert seen.shape == arr.shape and (seen == arr).all(), f"Pillow reads other pixels from {name}"
        assert (vips_pixels(path) == arr).all(), f"libvips reads other pixels from {name}"
        if name == "301x263":
            assert info.get("icc_profile") == srgb, "the colour profile is stored as given"
            assert abs(info["dpi"][0] - 300) < 0.01 and abs(info["dpi"][1] - 300) < 0.01, info["dpi"]
        else:
            assert "icc_profile" not in info and "dpi" not in info and "srgb" in info, info

        # ... and read back slab by slab, on several threads, into a view of a bigger array.
        found = native.png_read_slabs(path)
        assert found is not None, name
        assert (found["width"], found["height"]) == (arr.shape[1], arr.shape[0])
        assert found["version"] == (1 if sub_only else 2)
        assert found["icc"] == (srgb if name == "301x263" else None)
        assert (abs(found["ppi"] - 300) < 0.01) if name == "301x263" else found["ppi"] is None
        frame = np.full((arr.shape[0] + 2, arr.shape[1] + 3, 3), 99, np.uint8)
        target = frame[1:-1, 2:-1]
        with open(path, "rb") as fh, mmap.mmap(fh.fileno(), 0, access=mmap.ACCESS_READ) as mm:
            rows = found["rows_per"]

            def fill(i):
                native.png_read_slab(mm, found, i, target[i * rows:(i + 1) * rows])

            with ThreadPoolExecutor(4) as pool:
                list(pool.map(fill, range(len(found["slabs"]))))
        assert (target == arr).all(), f"the slab reader gets other pixels from {name}"
        assert (frame[0] == 99).all() and (frame[-1] == 99).all() and (frame[:, :2] == 99).all() \
            and (frame[:, -1] == 99).all(), "the slab reader wrote outside its rows"
assert len(native.png_read_slabs(tmp("w three slabs False.png"))["slabs"]) == 3
photo = scene(300, 400)
assert native.png_write(tmp("adaptive.png"), photo)["bytes"] < native.png_write(tmp("sub.png"), photo, sub_only=True)["bytes"], \
    "choosing a filter per row beats Sub on a photograph-like picture"

# The same bytes whatever the instruction set and thread count.
reference_bytes = open(tmp("w 301x263 False.png"), "rb").read()


def check_png_bytes(level):
    for threads in (1, 8):
        native.png_write(tmp("again.png"), shapes["301x263"], icc=srgb, ppi=300, threads=threads)
        assert open(tmp("again.png"), "rb").read() == reference_bytes, f"{level}, {threads} threads: other bytes"


each_level(check_png_bytes)

# More effort never makes a bigger file here, and every effort reads back.
by_effort = []
for effort in (1, 5, 9):
    by_effort.append(native.png_write(tmp("effort.png"), shapes["a crop"], effort=effort)["bytes"])
    assert (pillow_pixels(tmp("effort.png"))[0] == shapes["a crop"]).all()
assert by_effort[2] <= by_effort[1] <= by_effort[0], by_effort

# Names outside ASCII, and resolutions PNG can't hold (left out rather than written wrong).
odd = tmp("Mond \u263e \u0416\u4e2d.png")
for ppi in (4294967295.0, float("nan"), float("inf"), -3, 0, None, 1e300):
    native.png_write(odd, shapes["a crop"], ppi=ppi)
    seen, info = pillow_pixels(odd)
    assert (seen == shapes["a crop"]).all() and "dpi" not in info, (ppi, info)
    assert native.png_read_slabs(odd)["ppi"] is None
raises(OSError, native.png_write, tmp("no such folder/x.png"), shapes["1x1"])
raises(ValueError, native.png_write, tmp("x.png"), np.zeros((0, 5, 3), np.uint8))
raises(ValueError, native.png_write, tmp("x.png"), np.zeros((5, 5), np.uint8))
print(f"png write: {len(shapes)} shapes x 2 layouts identical in Pillow, libvips and the slab reader")

# -- PNG: files from the app's first (Python) writer still read ---------------------------


def write_png_v1(path, arr, rows_per, icc=None, ppi=None):
    """The layout formats.write_png made before the DLL: Sub filter, zlib, dfSL version 1."""
    h, w = arr.shape[:2]

    def chunk(tag, data):
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data))

    out = [b"\x89PNG\r\n\x1a\n", chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0))]
    if icc:
        out.append(chunk(b"iCCP", b"ICC Profile\0\0" + zlib.compress(icc, 9)))
    if ppi:
        out.append(chunk(b"pHYs", struct.pack(">IIB", round(ppi / 0.0254), round(ppi / 0.0254), 1)))
    out.append(chunk(b"dfSL", struct.pack(">BI", 1, rows_per)))
    adler, prefix = 1, b"\x78\x9c"
    for y0 in range(0, h, rows_per):
        flat = arr[y0:y0 + rows_per].reshape(-1, w * 3)
        lines = np.empty((flat.shape[0], 1 + w * 3), np.uint8)
        lines[:, 0] = 1
        lines[:, 1:4] = flat[:, :3]
        np.subtract(flat[:, 3:], flat[:, :-3], out=lines[:, 4:])
        deflate = zlib.compressobj(6, zlib.DEFLATED, -15)
        data = deflate.compress(lines.tobytes())
        data += deflate.flush(zlib.Z_FINISH if y0 + rows_per >= h else zlib.Z_FULL_FLUSH)
        adler = zlib.adler32(lines.tobytes(), adler)
        out.append(chunk(b"IDAT", prefix + data))
        prefix = b""
    out += [chunk(b"IDAT", struct.pack(">I", adler)), chunk(b"IEND", b"")]
    with open(path, "wb") as fh:
        fh.write(b"".join(out))


def read_all(path):
    found = native.png_read_slabs(path)
    assert found is not None, os.path.basename(path)
    out = np.empty((found["height"], found["width"], 3), np.uint8)
    data = open(path, "rb").read()
    for i in range(len(found["slabs"])):
        native.png_read_slab(data, found, i, out[i * found["rows_per"]:(i + 1) * found["rows_per"]])
    return found, out


old = picture(300, 211, seed=9)
write_png_v1(tmp("old.png"), old, 128, icc=srgb, ppi=72)
assert (pillow_pixels(tmp("old.png"))[0] == old).all(), "the stand-in for the old writer makes a valid PNG"
found, seen = read_all(tmp("old.png"))
assert (seen == old).all() and found["version"] == 1 and len(found["slabs"]) == 3
assert found["icc"] == srgb and abs(found["ppi"] - 72) < 0.01
print("png read: files from the first Python writer read back exactly")

# -- PNG: damage is reported, never shown as pixels ---------------------------------------
good = tmp("good.png")
subject = picture(700, 120, seed=11)
native.png_write(good, subject, threads=2)
good_bytes = open(good, "rb").read()
found, seen = read_all(good)
assert (seen == subject).all()


def variant(name, data):
    with open(tmp(name), "wb") as fh:
        fh.write(data)
    return tmp(name)


# A flipped bit anywhere in a slab: the chunk's checksum catches it.
offset, length = found["slabs"][0]
target = np.empty((found["rows_per"] if found["height"] > found["rows_per"] else found["height"], 120, 3), np.uint8)
for at in rng.integers(offset, offset + length, 40):
    bad = bytearray(good_bytes)
    bad[at] ^= 1 << int(rng.integers(0, 8))
    exc = raises(ValueError, native.png_read_slab, bytes(bad), found, 0, target)
    assert "damaged" in str(exc), exc
# Damage with a repaired checksum (a deliberate forgery, or a bad disk that hit both):
# the slab then fails to unpack, or unpacks to exactly its rows; it can never write more.
for at in rng.integers(offset + 2, offset + length, 40):
    bad = bytearray(good_bytes)
    bad[at] ^= 1 << int(rng.integers(0, 8))
    bad[offset + length:offset + length + 4] = struct.pack(">I", zlib.crc32(b"IDAT" + bytes(bad[offset:offset + length])))
    frame = np.full((target.shape[0] + 1, 120, 3), 77, np.uint8)
    try:
        native.png_read_slab(bytes(bad), found, 0, frame[:-1])
    except ValueError as exc:
        assert "damaged" in str(exc), exc
    assert (frame[-1] == 77).all()

# A slab that unpacks to far more than its rows (64 MB here) is refused without using the memory.
bomb = zlib.compressobj(9, zlib.DEFLATED, -15)
payload = b"\x78\x9c" + bomb.compress(bytes(64 << 20)) + bomb.flush()
tiny = [b"\x89PNG\r\n\x1a\n"]
for tag, data in ((b"IHDR", struct.pack(">IIBBBBB", 16, 16, 8, 2, 0, 0, 0)), (b"dfSL", struct.pack(">BI", 2, 16)),
                  (b"IDAT", payload), (b"IDAT", b"\0\0\0\1"), (b"IEND", b"")):
    tiny.append(struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data)))
bomb_info = native.png_read_slabs(variant("bomb.png", b"".join(tiny)))
assert bomb_info is not None and len(bomb_info["slabs"]) == 1
t = time.perf_counter()
exc = raises(ValueError, native.png_read_slab, b"".join(tiny), bomb_info, 0, np.empty((16, 16, 3), np.uint8))
assert "damaged" in str(exc) and time.perf_counter() - t < 0.5, exc

# Files that end early, or are not slab files at all: None, so they are opened the ordinary way.
for cut in (0, 7, 8, 30, 60, len(good_bytes) // 2, len(good_bytes) - 13, len(good_bytes) - 1):
    assert native.png_read_slabs(variant("cut.png", good_bytes[:cut])) is None, f"cut at {cut} bytes"
assert native.png_read_slabs(variant("no-iend.png", good_bytes[:-12])) is not None, "only IEND missing: all pixels are there"
Image.fromarray(subject).save(tmp("ordinary.png"))
assert native.png_read_slabs(tmp("ordinary.png")) is None
assert native.png_read_slabs(tmp("not there.png")) is None
assert native.png_read_slabs(variant("text.png", b"hello")) is None
assert native.png_read_slabs(variant("zero-height.png", good_bytes[:20] + bytes(4) + good_bytes[24:])) is None

# A colour profile that would unpack to gigabytes is not unpacked, and absurd resolutions are dropped.
head_end = 8 + 25
iccp = b"ICC Profile\0\0" + zlib.compress(bytes(64 << 20), 9)
phys = struct.pack(">IIB", 0xFFFFFFFF, 0xFFFFFFFF, 1)
extra = b"".join(struct.pack(">I", len(d)) + t + d + struct.pack(">I", zlib.crc32(t + d))
                 for t, d in ((b"iCCP", iccp), (b"pHYs", phys)))
without = good_bytes[:head_end] + good_bytes[head_end + 13:]          # drop the 13-byte sRGB chunk
t = time.perf_counter()
loaded = native.png_read_slabs(variant("icc-bomb.png", without[:head_end] + extra + without[head_end:]))
assert loaded is not None and loaded["icc"] is None and loaded["ppi"] is None
assert time.perf_counter() - t < 1.0, "the oversized profile was unpacked"
raises(ValueError, native.png_read_slab, good_bytes, found, 0, np.empty((3, 120, 3), np.uint8))   # wrong shape
raises(ValueError, native.png_read_slab, good_bytes, found, 0, np.empty(target.shape, np.uint16))
# The map can be closed after a failed read: the error keeps no hold on it.
with open(good, "rb") as fh:
    mm = mmap.mmap(fh.fileno(), 0, access=mmap.ACCESS_READ)
    kept = raises(ValueError, native.png_read_slab, mm, dict(found, slabs=[(offset + 1, length)]), 0, target)
    mm.close()
    del kept
print("png read: flipped bits, forged checksums, oversized slabs and profiles, and cut files are all caught")

# -- PNG: progress and cancel ----------------------------------------------------------------
steps = []
native.png_write(tmp("progress.png"), tall, on_progress=steps.append, threads=2)
assert steps == sorted(steps) and steps[-1] == 100.0 and len(steps) >= 3, steps

stop = threading.Event()
stop.set()
raises(native.Cancelled, native.png_write, tmp("cancelled.png"), tall, cancel=stop)
assert not os.path.exists(tmp("cancelled.png")), "a cancelled PNG is deleted"
stop = threading.Event()
raises(native.Cancelled, native.png_write, tmp("cancelled.png"), tall, cancel=stop, threads=1,
       on_progress=lambda p: stop.set())
assert not os.path.exists(tmp("cancelled.png"))


def broken(percent):
    raise KeyError("from the callback")


assert "from the callback" in str(raises(KeyError, native.png_write, tmp("cancelled.png"), tall, on_progress=broken))
assert not os.path.exists(tmp("cancelled.png")), "a write stopped by an error in the callback leaves no file"
import formats                        # noqa: E402
assert native.Cancelled is formats.Cancelled, "a cancelled call raises the engine's own Cancelled"

# The engine may import native while formats is still loading (before its Cancelled
# exists); a cancelled call must raise formats.Cancelled all the same.
folder = tmp("early-import")
os.makedirs(folder)
shutil.copy(os.path.join(REPO, "native.py"), folder)
shutil.copy(os.path.join(REPO, "dfv_core.dll"), folder)
with open(os.path.join(folder, "formats.py"), "w") as fh:
    fh.write("import native\n\n\nclass Cancelled(Exception):\n    pass\n")
probe = ("import threading, numpy, formats, native\n"
         "stop = threading.Event(); stop.set()\n"
         "try:\n    native.resize(numpy.zeros((4, 4, 3), numpy.uint8), 2, 2, cancel=stop)\n"
         "except formats.Cancelled:\n    print('the engine class', native.Cancelled is formats.Cancelled)")
run = subprocess.run([sys.executable, "-c", probe], capture_output=True, text=True, cwd=folder)
assert run.stdout.strip() == "the engine class True", run.stdout + run.stderr
print("png write: progress rises to 100; cancel and callback errors leave no file")

# -- resize: against Pillow's Lanczos ---------------------------------------------------------
view_host = scene(260, 340)
src = view_host[20:200, 30:270]                 # 240 x 180, a view into a bigger array
assert native._rgb8(src) is src


def pillow_lanczos(a, w, h, box=None):
    return np.asarray(Image.fromarray(a).resize((w, h), Image.LANCZOS, box=box))


cases = {"3.33x smaller": (72, 54), "not a whole ratio": (61, 47), "1.5x larger": (360, 270),
         "2.7x larger": (648, 486), "wider and flatter": (500, 60), "one pixel": (1, 1)}
worst = 99.0


def check_resize(level):
    global worst
    for name, (w, h) in cases.items():
        got = native.resize(src, w, h, threads=4)
        assert got.shape == (h, w, 3) and got.dtype == np.uint8
        want = pillow_lanczos(np.ascontiguousarray(src), w, h)
        db = psnr(got, want)
        worst = min(worst, db)
        assert db >= 45 and np.abs(got.astype(int) - want).max() <= 2, f"{level} {name}: {db:.1f} dB against Pillow"
        assert (native.resize(src, w, h, threads=1) == got).all(), f"{level} {name}: one thread gives other pixels"
        assert (native.resize(np.ascontiguousarray(src), w, h) == got).all(), f"{level} {name}: a view gives other pixels"
    # A box between pixels: the same part of the picture as Pillow's box.
    box = (30.3, 20.6, 150.4, 112.8)
    for w, h in ((64, 48), (301, 226)):
        got = native.resize(src, w, h, box=box)
        want = pillow_lanczos(np.ascontiguousarray(src), w, h, box=(box[0], box[1], box[0] + box[2], box[1] + box[3]))
        assert psnr(got, want) >= 45, f"{level} box -> {w}x{h}: {psnr(got, want):.1f} dB against Pillow"


each_level(check_resize)

# Linear light: against the same Lanczos done by Pillow on linear floats.


def to_linear(a):
    s = a.astype(np.float64) / 255
    return np.where(s <= 0.04045, s / 12.92, ((s + 0.055) / 1.055) ** 2.4)


def to_srgb8(lin):
    lin = np.clip(lin, 0, 1)
    s = np.where(lin <= 0.0031308, lin * 12.92, 1.055 * lin ** (1 / 2.4) - 0.055)
    return np.round(s * 255).astype(np.uint8)


for name, (w, h) in cases.items():
    lin = to_linear(np.ascontiguousarray(src)).astype(np.float32)
    planes = [Image.fromarray(np.ascontiguousarray(lin[:, :, c])).resize((w, h), Image.LANCZOS) for c in range(3)]
    want = to_srgb8(np.dstack([np.asarray(p) for p in planes]))
    got = native.resize(src, w, h, linear=True)
    assert psnr(got, want) >= 45 and np.abs(got.astype(int) - want).max() <= 2, f"linear {name}: {psnr(got, want):.1f} dB"
stripes = np.zeros((8, 64, 3), np.uint8)
stripes[:, ::2] = 255
assert abs(int(native.resize(stripes, 8, 2, linear=True)[1, 4, 0]) - 188) <= 2, "black and white average to 188 in linear light"
assert abs(int(native.resize(stripes, 8, 2)[1, 4, 0]) - 128) <= 2

# A soft blob between pixels must come out where the geometry says.
yy, xx = np.mgrid[:180, :240]
bx, by = 131.37, 77.81
blob = np.round(40 + 180 * np.exp(-((xx - bx) ** 2 + (yy - by) ** 2) / (2 * 5.5 ** 2))).astype(np.uint8)
blob = np.dstack([blob] * 3)
worst_shift = 0.0
for name, (w, h, box) in {"3.33x smaller": (72, 54, None), "1.5x larger": (360, 270, None),
                          "unequal": (97, 131, None), "box, smaller": (50, 39, (60.6, 20.2, 140.7, 110.3)),
                          "box, larger": (211, 181, (100.25, 50.75, 70.5, 60.5))}.items():
    out = native.resize(blob, w, h, box=box).astype(np.float64)[:, :, 0] - 40
    x0, y0, bw, bh = box or (0, 0, 240, 180)
    oy, ox = np.mgrid[:h, :w]
    ex = (out * ox).sum() / out.sum() - ((bx + 0.5 - x0) / (bw / w) - 0.5)
    ey = (out * oy).sum() / out.sum() - ((by + 0.5 - y0) / (bh / h) - 0.5)
    worst_shift = max(worst_shift, abs(ex), abs(ey))
    assert abs(ex) < 0.02 and abs(ey) < 0.02, f"resize {name}: the blob is {ex:+.4f}, {ey:+.4f} px off"

same = native.resize(src, 240, 180)
assert (same == src).all(), "a resize to the same size is a copy"
into = np.full((60, 80, 3), 5, np.uint8)
assert native.resize(src, 72, 54, out=into[3:57, 4:76]) is not None and (into[3:57, 4:76] == native.resize(src, 72, 54)).all()
assert (into[:3] == 5).all() and (into[:, :4] == 5).all() and (into[57:] == 5).all() and (into[:, 76:] == 5).all()
raises(ValueError, native.resize, src, 0, 10)
raises(ValueError, native.resize, src, 10, 10, box=(0, 0, 241, 180))
raises(ValueError, native.resize, src, 10, 10, box=(float("nan"), 0, 10, 10))
raises(ValueError, native.resize, np.zeros((0, 4, 3), np.uint8), 10, 10)
raises(ValueError, native.resize, src, 10, 10, out=np.empty((10, 11, 3), np.uint8))
print(f"resize: {worst:.1f} dB or better against Pillow LANCZOS; blob placed within {worst_shift:.4f} px")

# -- turned crops: known points -----------------------------------------------------------------
points = [(324.8, 260.3), (410.1, 264.7), (365.0, 300.0), (334.4, 335.9), (403.75, 328.25)]   # pixel indices
yy, xx = np.mgrid[:600, :800]
field = np.full((600, 800), 30.0)
for px, py in points:
    field += 200 * np.exp(-((xx - px) ** 2 + (yy - py) ** 2) / (2 * 3.0 ** 2))
field = np.dstack([np.round(field).astype(np.uint8)] * 3)
box = (365.4, 295.7, 260.0, 200.0)               # centre x, centre y, width, height
worst_turn = 0.0


def check_turns(level):
    global worst_turn
    for angle in (0, 7.3, 30, 90, -90, 180):
        for out_w, out_h in ((260, 200), (130, 100), (390, 300), (182, 140)):   # 1x, 0.5x, 1.5x, 0.7x
            scale = out_w / box[2]
            out = native.turned_crop(field, box, angle, out_w, out_h, threads=4)
            assert out.shape == (out_h, out_w, 3)
            t = math.radians(angle)
            c, s = math.cos(t), math.sin(t)
            for px, py in points:
                dx, dy = px + 0.5 - box[0], py + 0.5 - box[1]
                want_x = (c * dx + s * dy) * scale + out_w / 2 - 0.5
                want_y = (-s * dx + c * dy) * scale + out_h / 2 - 0.5
                reach = math.ceil(4 * 3.0 * scale) + 2
                x0, y0 = round(want_x) - reach, round(want_y) - reach
                assert x0 >= 0 and y0 >= 0 and x0 + 2 * reach < out_w and y0 + 2 * reach < out_h
                patch = out[y0:y0 + 2 * reach + 1, x0:x0 + 2 * reach + 1, 0].astype(np.float64) - 30
                gy, gx = np.mgrid[y0:y0 + 2 * reach + 1, x0:x0 + 2 * reach + 1]
                ex = (patch * gx).sum() / patch.sum() - want_x
                ey = (patch * gy).sum() / patch.sum() - want_y
                worst_turn = max(worst_turn, abs(ex), abs(ey))
                assert abs(ex) < 0.05 and abs(ey) < 0.05, \
                    f"{level} turned {angle} deg x{scale:.2f}: point {px},{py} is {ex:+.4f}, {ey:+.4f} px off"


each_level(check_turns)

# Where the geometry lands on whole pixels the result is an exact copy.
noise = rng.integers(0, 256, (300, 400, 3), dtype=np.uint8)
level_crop = noise[100:180, 140:260]                               # centre (200, 140), 120 x 80
assert (native.turned_crop(noise, (200, 140, 120, 80), 0, 120, 80) == level_crop).all()
assert (native.turned_crop(noise, (200, 140, 120, 80), 180, 120, 80) == level_crop[::-1, ::-1]).all()
quarter = noise[80:200, 160:240]                                   # the 80 x 120 upright area of the turned box
assert (native.turned_crop(noise, (200, 140, 120, 80), 90, 120, 80) == np.rot90(quarter, 1)).all()
assert (native.turned_crop(noise, (200, 140, 120, 80), -90, 120, 80) == np.rot90(quarter, -1)).all()
# A level "turned" crop with scaling is the plain resize of that crop.
shrunk = native.turned_crop(field, box, 0, 130, 100)
direct = native.resize(field, 130, 100, box=(box[0] - 130, box[1] - 100, 260, 200))
assert psnr(shrunk, direct) >= 40, f"{psnr(shrunk, direct):.1f} dB"
# A pixel centred off the picture takes the edge's colour (as imaging._native_turned): a box
# that reaches the edge with its size rounded up has its last row a hair past it, which once
# came out black. A box wholly outside is refused in plain words.
corner = native.turned_crop(np.full((50, 50, 3), 200, np.uint8), (0, 0, 40, 40), 0, 40, 40)
assert (corner == 200).all()
grey = np.full((600, 800, 3), 180, np.uint8)
for edge_box, out_w, out_h, angle in (((400, 300, 800, 600), 533, 400, 0), ((400, 300, 800, 600), 533, 401, 0),
                                      ((400, 300, 800, 600), 1201, 901, 0), ((700, 550, 200, 100), 130, 66, 0),
                                      ((400, 300, 800, 600), 533, 400, 180)):
    edge = native.turned_crop(grey, edge_box, angle, out_w, out_h)
    assert (edge == 180).all(), f"{edge_box} -> {out_w} x {out_h}: {int((edge != 180).any(axis=2).sum())} pixels off"
assert "outside" in str(raises(ValueError, native.turned_crop, noise, (-500, -500, 20, 20), 10, 20, 20))
assert native.turned_crop_bytes(noise.shape, (200, 140, 120, 80), 0, 120, 80) == 120 * 80 * 3
assert native.turned_crop_bytes(noise.shape, (200, 140, 120, 80), 30, 60, 40) > 60 * 40 * 3
print(f"turned crop: known points within {worst_turn:.4f} px at 0, 7.3, 30, 90, -90, 180 degrees, 0.5x to 1.5x")

# -- resize and turned crop: progress and cancel --------------------------------------------------
big = scene(1500, 2000)
steps = []
native.resize(big, 1000, 750, linear=True, threads=1, on_progress=steps.append)
assert steps == sorted(steps) and steps[-1] == 100.0 and 0 <= steps[0], steps
steps = []
native.turned_crop(big, (1000, 750, 1200, 900), 12, 1800, 1350, threads=1, on_progress=steps.append)
assert steps == sorted(steps) and steps[-1] == 100.0 and any(0 < p <= 50 for p in steps), steps
stop = threading.Event()
stop.set()
raises(formats.Cancelled, native.resize, big, 1000, 750, cancel=stop)
raises(formats.Cancelled, native.turned_crop, big, (1000, 750, 1200, 900), 12, 1800, 1350, cancel=stop)
# Cancelled from another thread part-way: the job is sized to take a third of a second
# on one thread of the fastest PC there is, so the request always arrives while it runs.
stop = threading.Event()
threading.Timer(0.03, stop.set).start()
t = time.perf_counter()
raises(formats.Cancelled, native.turned_crop, big, (1000, 750, 1200, 900), 12, 8000, 6000, threads=1, cancel=stop)
assert time.perf_counter() - t < 5, "cancel did not cut a long turned crop short"
assert "from the callback" in str(raises(KeyError, native.resize, big, 1000, 750, threads=1, on_progress=broken))
print("resize / turned crop: progress rises to 100, cancel and callback errors stop the work")

# -- 8. what goes in: paths and pixel types ---------------------------------------------------------
# A file name with a NUL in it would be cut short at the NUL by the DLL (and by Windows): the
# picture would land in another file than the one asked for.
arr = picture(60, 80)
victim = tmp("x.txt")
with open(victim, "wb") as fh:
    fh.write(b"not a picture")
before = set(os.listdir(TMP))
for name in (victim + "\0.png", tmp("\0"), "\0", tmp("a\0b.png").encode()):
    exc = raises(ValueError, native.png_write, name, arr)
    assert "null" in str(exc), exc
    out = np.empty((60, 80, 3), np.uint8)
    raises(ValueError, native.png_decode, name, out)
    assert native.png_probe(name) is None and native.png_read_slabs(victim) is None
with open(victim, "rb") as fh:
    assert fh.read() == b"not a picture", "a name with a NUL in it overwrote the file named before the NUL"
assert set(os.listdir(TMP)) == before, f"files were made: {set(os.listdir(TMP)) - before}"
# str, bytes and os.PathLike all name the same file, Unicode included
for n, name in enumerate((tmp("p-str é.png"), os.fsencode(tmp("p-bytes é.png")), __import__("pathlib").Path(tmp("p-path é.png")))):
    native.png_write(name, arr)
    assert os.path.exists(name), name
    if isinstance(name, bytes):                 # (to the readers bytes are a file's contents, not its name)
        name = os.fsdecode(name)
    assert native.png_probe(name)["width"] == 80 and native.png_read_slabs(name)["height"] == 60
    out = np.zeros((60, 80, 3), np.uint8)
    assert native.png_decode(name, out) == {"rows": 60, "warning": None} and np.array_equal(out, arr)
    os.remove(name)

# Pixels that are not uint8 are refused: a cast would wrap 16-bit samples around and turn
# floats from 0 to 1 into black, and nobody would be told.
wrong = {"float32 0..1": arr.astype(np.float32) / 255, "float64": arr.astype(np.float64),
         "uint16": arr.astype(np.uint16) * 256 + 37, "int16": arr.astype(np.int16) - 100,
         "int8": arr.view(np.int8), "bool": arr > 127, "int64 (a list of ints)": arr.tolist()}
calls = {"png_write": lambda a: native.png_write(tmp("wrong.png"), a),
         "half": native.half,
         "resize": lambda a: native.resize(a, 40, 30),
         "resize, linear": lambda a: native.resize(a, 40, 30, linear=True),
         "affine": lambda a: native.affine(a, 40, 30, (1, 0, 0, 0, 1, 0)),
         "turned_crop": lambda a: native.turned_crop(a, (40, 30, 40, 30), 5.0, 40, 30)}
for kind, pixels in wrong.items():
    for what, call in calls.items():
        exc = raises(ValueError, call, pixels)
        assert "uint8" in str(exc), f"{what} with {kind}: {exc}"
    assert not os.path.exists(tmp("wrong.png")), f"png_write with {kind} left a file"
for what, call in calls.items():                 # uint8 in any layout is taken as before
    whole = call(arr)
    for label, view in (("every row a slice of a wider picture", np.hstack([arr, arr])[:, :80]),
                        ("Fortran order", np.asfortranarray(arr)), ("mirrored", arr[:, ::-1][:, ::-1])):
        again = call(view)
        assert (again == whole) if isinstance(whole, dict) else np.array_equal(again, whole), f"{what}: {label}"
os.remove(tmp("wrong.png"))
print("paths: a NUL in a name is refused and nothing is written; str, bytes and PathLike name the same file; "
      "pixels of any type but uint8 are refused by png_write, half, resize, affine and turned_crop")

# -- 9. resize: nothing between its two passes is cut off -------------------------------------------
# A hard edge makes Lanczos overshoot: below black and above white after the first pass, back in
# range after the second. Cutting the overshoot off in between (as 8-bit passes do) darkens or
# lightens what lies beside an edge by several levels.
edge = np.zeros((600, 900, 3), np.uint8)
edge[::7] = 255
edge[:, ::5] = 255 - edge[:, ::5]


def float_lanczos(planes, w, h, box):
    """Pillow's Lanczos on 32-bit floats: nothing is rounded or cut off on the way."""
    return np.dstack([np.asarray(Image.fromarray(np.ascontiguousarray(planes[:, :, c], np.float32), "F")
                                 .resize((w, h), Image.LANCZOS, box=box)) for c in range(3)])


worst_edge = 0
for (w, h), box in (((300, 200), None), ((450, 300), None), ((1350, 900), None), ((900, 600), (0.5, 0.5, 899, 599))):
    theirs = None if box is None else (box[0], box[1], box[0] + box[2], box[1] + box[3])
    for linear in (False, True):
        got = native.resize(edge, w, h, linear=linear, box=box).astype(int)
        if linear:
            want = to_srgb8(float_lanczos(to_linear(edge), w, h, theirs)).astype(int)
        else:
            want = np.clip(np.rint(float_lanczos(edge, w, h, theirs)), 0, 255).astype(int)
        off = int(np.abs(got - want).max())
        worst_edge = max(worst_edge, off)
        assert off <= 2, f"resize to {w} x {h}, linear={linear}: {off} levels from an unclipped Lanczos"
print(f"resize: hard edges come out as an unclipped float Lanczos makes them, within {worst_edge} level(s) "
      f"(nothing is cut off between the passes)")

print(f"test_native: all passed in {time.perf_counter() - started:.1f} s")
