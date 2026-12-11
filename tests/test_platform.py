"""What the machine gives the engine, and what the engine asks of it:

  - OpenBLAS is held to one thread before numpy loads (its per-thread buffers
    were most of a gigabyte on a 32-thread PC, for nothing the app uses),
  - the loader runs only as many workers as there is room for when the
    full-size picture isn't held (top > 0) too,
  - libvips' colour conversion and the turning of sideways photos are done a
    band at a time on the pool, give the same pixels as converting the whole
    picture at once, and stop when the load is called off,
  - the memory libvips' whole-picture decoders take (WebP, progressive JPEG,
    interlaced PNG) is counted before the load and before a save from the file,
  - there is no fixed cap on pixels built in memory: the free memory decides,
  - a turned crop too big for the free memory goes through a temporary file,
    with the same result,
  - a grey JPEG XL with a grey profile other than sRGB's shows and saves what
    LittleCMS and libjxl make of it.

The whole script is run again against a copy of the engine without dfv_core.dll.
"""
import os
import shutil
import subprocess
import sys
import time

import imagecodecs
import pyvips
import tifffile
from PIL import Image

from _util import REPO, formats, im, np, opened, photo, raises, tmp, to_srgb

MB = 1 << 20
HERE = os.path.dirname(os.path.abspath(__file__))


def vips(pixels, interpretation="srgb"):
    h, w = pixels.shape[:2]
    bands = 1 if pixels.ndim == 2 else pixels.shape[2]
    fmt = {np.dtype(np.uint8): "uchar", np.dtype(np.uint16): "ushort"}[pixels.dtype]
    return pyvips.Image.new_from_memory(np.ascontiguousarray(pixels), w, h, bands, fmt).copy(
        interpretation=interpretation)


def turned(img, orientation):
    img = img.copy()
    img.set_type(pyvips.GValue.gint_type, "orientation", orientation)
    return img


# -- OpenBLAS: one thread, set before numpy is first imported ---------------------------------
probe = ("import ctypes, ctypes.wintypes as w, os, sys; sys.path.insert(0, sys.argv[1]); import imaging\n"
         "class C(ctypes.Structure):\n"
         "    _fields_ = [('cb', w.DWORD), ('pf', w.DWORD)] + [(n, ctypes.c_size_t) for n in 'a b c d e f g h'.split()]\n"
         "c = C(); c.cb = ctypes.sizeof(c); k = ctypes.WinDLL('kernel32'); k.GetCurrentProcess.restype = w.HANDLE\n"
         "k.K32GetProcessMemoryInfo.argtypes = [w.HANDLE, ctypes.c_void_p, w.DWORD]\n"
         "k.K32GetProcessMemoryInfo(k.GetCurrentProcess(), ctypes.byref(c), c.cb)\n"
         "print(os.environ.get('OPENBLAS_NUM_THREADS'), c.g >> 20)")
env = {k: v for k, v in os.environ.items() if k != "OPENBLAS_NUM_THREADS"}
done = subprocess.run([sys.executable, "-c", probe, REPO], env=env, capture_output=True, text=True, timeout=120)
threads, private = done.stdout.split()
assert threads == "1", done.stdout + done.stderr
assert int(private) < 300, f"{private} MB committed just by importing the engine"
env["OPENBLAS_NUM_THREADS"] = "4"       # a setting the user made is left alone
done = subprocess.run([sys.executable, "-c", probe, REPO], env=env, capture_output=True, text=True, timeout=120)
assert done.stdout.split()[0] == "4", done.stdout + done.stderr
print(f"OpenBLAS: one thread unless told otherwise; importing the engine commits {private} MB")

# -- workers when the full-size picture isn't held --------------------------------------------
side = 3072
pic = photo(side, side, seed=3)
path = tmp("tiled.tif")
tifffile.imwrite(path, pic, tile=(256, 256), compression="zlib")
plenty = opened(path, ram=4096 * MB)
assert plenty.top == 0 and (plenty.levels[0] == pic).all()
capped = []
for ram in range(56, 14, -2):
    store = opened(path, ram=ram * MB)
    if store.top == 0 or "libvips" in store.how:
        continue
    band = store.band_h * store.width * 3
    assert store._workers * band <= store._work_room, (ram, store._workers, band, store._work_room)
    assert (store.levels[store.top] == plenty.levels[store.top]).all(), ram
    if store._workers < im.worker_count():
        capped.append((ram, store.top, store._workers))
assert capped, "no memory figure tried left the loader short of room for every worker"
print(f"tiled TIFF held from level 1 down: workers cut to fit, e.g. {capped[-1][2]} at "
      f"{capped[-1][0]} MB (of {im.worker_count()})")

# -- libvips' conversion, a band at a time on the pool ----------------------------------------
H, W = 1500, 1100
base = photo(H, W, seed=5)
sources = {
    "cmyk.jpg": lambda p: vips(base).colourspace("cmyk").jpegsave(p, Q=95),
    "cmyk_turned.jpg": lambda p: turned(vips(np.rot90(base, 1)).colourspace("cmyk"), 6).jpegsave(p, Q=95),
    "grey_turned.jpg": lambda p: turned(vips(np.rot90(base, -1)).colourspace("b-w"), 8).jpegsave(p, Q=95),
    "rgba.webp": lambda p: vips(np.dstack([base, (base[..., :1] // 2 + 64)])).webpsave(p, lossless=True),
    "rgb16.png": lambda p: vips(base.astype(np.uint16) * 257, "rgb16").pngsave(p, compression=1),
    "turned.jpg": lambda p: turned(vips(np.rot90(base, 1)), 6).jpegsave(p, Q=95),
    "progressive.jpg": lambda p: vips(base).jpegsave(p, Q=95, interlace=True),
}
for name, make in sources.items():
    make(tmp(name))
reference = {}
for name in sources:
    # Before: the whole picture converted at once (then turned upright).
    whole = im._to_srgb8(pyvips.Image.new_from_file(tmp(name))).autorot()
    reference[name] = np.ndarray(buffer=whole.write_to_memory(), dtype=np.uint8, shape=(whole.height, whole.width, 3))
    assert reference[name].shape == (H, W, 3), (name, reference[name].shape)
for name in sources:
    store = opened(tmp(name), ram=4096 * MB)
    assert ("libvips" in store.how or name == "rgb16.png") and store.top == 0, (name, store.how)
    assert (store.levels[0] == reference[name]).all(), name
    # Short of memory: fewer bands handed over at once, the same picture (shown as
    # stored when it is sideways: turning it needs the whole picture in memory).
    unpacked = im._vips_decode_memory(pyvips.Image.new_from_file(tmp(name)))    # (WebP, progressive JPEG)
    small = opened(tmp(name), ram=6 * MB + int(unpacked / im.RAM_SHARE))
    assert small.top >= 1, (name, small.top)
    expect = store.levels
    if "turned" in name:
        stored = np.ascontiguousarray(np.rot90(reference[name], 1 if "grey" not in name else -1))
        expect = [stored]
        while len(expect) <= small.top:
            expect.append(im._half(expect[-1]))
    assert (small.levels[small.top] == expect[small.top]).all(), name
print(f"{len(sources)} files libvips converts or turns: band by band on the pool, the same pixels as before")

# Called off part-way: the conversions stop, the load ends at once.
big = tmp("cmyk_big.jpg")
turned(vips(np.rot90(photo(4000, 3000, seed=6), 1)).colourspace("cmyk"), 6).jpegsave(big, Q=90)
real = im._srgb8_rows
calls = [0]
target = []


def counting(raw, rows, width, kind):
    calls[0] += 1
    if calls[0] == 4 and target:
        target[0].cancel()
    return real(raw, rows, width, kind)


im._srgb8_rows = counting
try:
    started = time.perf_counter()
    store = im.ImageStore.open(big, ram=4096 * MB)
    target.append(store)
    assert store.done.wait(20)
    took = time.perf_counter() - started
finally:
    im._srgb8_rows = real
assert store.cancelled and not store.band_done.all()
bands = -(-store.width // im.BAND)
assert calls[0] < bands // 2 and took < 10, (calls, bands, took)
print(f"sideways CMYK photo called off after 4 of {bands} bands: {calls[0]} converted in all, done in {took:.2f} s")

# -- memory libvips' own decoders take --------------------------------------------------------
wide = photo(2400, 3200, seed=7)
whole_kinds = {
    "wide.webp": lambda p: vips(wide).webpsave(p, Q=90),
    "wide_progressive.jpg": lambda p: vips(wide).jpegsave(p, Q=90, interlace=True),
    "wide_interlaced.png": lambda p: vips(wide).pngsave(p, interlace=True, compression=1),
}
streamed = tmp("wide.jpg")
vips(wide).jpegsave(streamed, Q=90)
for name, make in whole_kinds.items():
    make(tmp(name))
    unpacked = im._vips_decode_memory(pyvips.Image.new_from_file(tmp(name), access="sequential"))
    assert unpacked >= wide.size, (name, unpacked)
assert im._vips_decode_memory(pyvips.Image.new_from_file(streamed, access="sequential")) == 0
for name in whole_kinds:
    path = tmp(name)
    ram = int((wide.size * 1.34 + im._vips_decode_memory(pyvips.Image.new_from_file(path))) / im.RAM_SHARE) + MB
    store = opened(path, ram=ram)
    assert store.top == 0, (name, store.top)
    # Not room for both the levels and the decoder's copy: the levels are held smaller.
    store = opened(path, ram=ram - 8 * MB)
    if store.how == "PNG via dfv_core":
        # dfv_core.dll unpacks an interlaced PNG straight into the picture, on as few
        # threads as there is room for: there is no whole copy beside it to make room for.
        assert store.top == 0, (name, store.top)
    else:
        assert store.top >= 1 and pyvips.Image.new_from_file(path) is not None, (name, store.top)
    error = raises(formats.TooBig, im.ImageStore.open, path, ram=12 * MB)
    assert "unpacked whole" in str(error) and "Close other programs" in str(error), str(error)
    plain = opened(streamed, ram=ram - 8 * MB)
    assert plain.top == 0, plain.top                    # a JPEG read a few rows at a time isn't touched
print(f"{len(whole_kinds)} kinds libvips unpacks whole: counted, levels held smaller, refused in plain words")

# Saved straight from such a file (too big to have been held): the decoder's copy is counted too.
real_ram = im.available_ram
try:
    need = im._vips_decode_memory(pyvips.Image.new_from_file(tmp("wide.webp")))
    saving = formats.SAVE["png"].working_memory(wide.size, False)      # room for the saving, half the unpacking
    im.available_ram = lambda: int((saving + need // 2) / im.RAM_SHARE)
    error = raises(ValueError, im.export_image, tmp("wide.webp"), tmp("from_webp.png"), fmt="png")
    assert "unpacked whole" in str(error), str(error)
    im.available_ram = lambda: 4096 * MB
    im.export_image(tmp("wide.webp"), tmp("from_webp.png"), fmt="png")
finally:
    im.available_ram = real_ram
assert not os.path.exists(tmp("from_webp.png.part"))
print("saving straight from a WebP: refused in plain words when its unpacking won't fit, saved when it does")

# -- no fixed cap on pixels built in memory ---------------------------------------------------
assert im.IN_RAM_LIMIT is None
array = next(f for key, f in formats.SAVE.items() if key not in formats.STREAMED and formats.saver(f) == "array")
try:
    im.available_ram = lambda: 512 * 1024**3
    im.check_memory(array, 60_000, 50_000, built=True)          # 9 GB of pixels: fine on a PC with room
    im.available_ram = lambda: 2 * 1024**3
    error = raises(ValueError, im.check_memory, array, 60_000, 50_000, built=True)
    assert "can be spared" in str(error), str(error)
finally:
    im.available_ram = real_ram
print(f"no fixed cap: {array.name} at 60,000 x 50,000 px is let through when memory allows, refused when not")

# -- a turned crop too big to hold goes through a temporary file ------------------------------
src = tmp("turn_src.png")
Image.fromarray(photo(900, 1200, seed=8)).save(src)
box = (600.0, 450.0, 700.0, 500.0)
rooms = []
real_turn = im._turned_crop


def squeezed(img, box, angle, out_w, out_h, linear, temp, room, on_progress, cancel):
    rooms.append(room)
    return real_turn(img, box, angle, out_w, out_h, linear, temp, 0, on_progress, cancel)


ok = im.export_image(src, tmp("turn_ram.png"), box=box, angle=17.0, out_size=(700, 500), fmt="png")
im._turned_crop = squeezed
try:
    im.export_image(src, tmp("turn_file.png"), box=box, angle=17.0, out_size=(700, 500), fmt="png")
finally:
    im._turned_crop = real_turn
assert rooms and rooms[0] > 0
assert (np.asarray(Image.open(tmp("turn_ram.png"))) == np.asarray(Image.open(tmp("turn_file.png")))).all()
assert not [n for n in os.listdir(os.path.dirname(src)) if n.endswith((".v", ".part"))]
print("turned crop: through a temporary file when short of memory, the same picture, nothing left behind")

# -- grey JPEG XL with a grey gamma-1.8 profile -----------------------------------------------
ramp = np.tile(np.arange(256, dtype=np.uint8), (64, 1))
gamma = dict(transfer=imagecodecs.JPEGXL.TRANSFER_FUNCTION.GAMMA, gamma=1 / 1.8)
kept = tmp("grey18.jxl")
with open(kept, "wb") as fh:
    fh.write(imagecodecs.jpegxl_encode(ramp, lossless=True, **gamma))
store = opened(kept)
assert store.icc is not None and (store.levels[0][..., 0] == ramp).all()   # shown as stored, with its profile
im.export_image(store, tmp("grey18.png"), fmt="png")
saved = np.asarray(Image.open(tmp("grey18.png")).convert("L"))[0]
for v in (16, 64, 128, 192):
    lcms = int(to_srgb(store.icc, v, "L")[0])
    assert abs(int(saved[v]) - lcms) <= 1, (v, saved[v], lcms)
blob = imagecodecs.jpegxl_encode(ramp, distance=0.5, **gamma)
lossy = tmp("grey18_lossy.jxl")
with open(lossy, "wb") as fh:
    fh.write(blob)
store = opened(lossy)
libjxl = np.asarray(imagecodecs.jpegxl_decode(blob, transfer=imagecodecs.JPEGXL.TRANSFER_FUNCTION.SRGB))
assert (store.levels[0][..., 0] == libjxl.reshape(64, 256, -1)[..., 0]).all()
print("grey JPEG XL, gamma 1.8: lossless saved as LittleCMS converts it, lossy shown as libjxl converts it")

# -- the same without dfv_core.dll ------------------------------------------------------------
if im.native.available and not os.environ.get("DFV_PLATFORM_BARE"):
    bare = tmp("engine-without-dll")
    os.makedirs(bare)
    for name in os.listdir(REPO):
        if name.endswith(".py"):
            shutil.copy(os.path.join(REPO, name), bare)
    done = subprocess.run([sys.executable, os.path.abspath(__file__)], env=dict(os.environ, DFV_ENGINE=bare,
                          DFV_PLATFORM_BARE="1"), stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
                          encoding="utf-8", errors="replace", timeout=600)
    assert done.returncode == 0, f"fails without dfv_core.dll:\n{done.stdout[-4000:]}"
    print("all of the above again without dfv_core.dll: ok")
print("ok")
