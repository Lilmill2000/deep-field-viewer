"""native.png_probe / native.png_decode: any PNG, decoded on many cores.

PNGs of every colour type, bit depth, filter, interlacing, tRNS and chunk
layout are made here from known samples. What the decoder gives must be those
samples turned to RGB by the book, and must be what Pillow and libvips make of
the same file; on one thread and on many, at every instruction set. Damaged
and cut-off files must be reported, with the good rows counted truthfully,
and nothing may be written outside the rows handed in. A stream whose own
checksum (the Adler-32 at its end) is wrong or missing, and a chunk whose
name was hit, decode with a warning.
Run on its own:  .venv\\Scripts\\python.exe tests\\test_native_png.py
"""
import atexit
import io
import itertools
import mmap
import os
import shutil
import struct
import sys
import tempfile
import threading
import time
import zlib

REPO = os.environ.get("DFV_ENGINE") or os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, REPO)

import imagecodecs                    # noqa: E402
import numpy as np                    # noqa: E402
import pyvips                         # noqa: E402
from PIL import Image                 # noqa: E402

import formats                        # noqa: E402
import native                         # noqa: E402

assert native.available, f"dfv_core.dll did not load ({native.why_unavailable}); build it with native\\build.ps1"
assert native.extras, "dfv_core.dll is older than native.py: build it with native\\build.ps1"

TMP = tempfile.mkdtemp(prefix="dfv-native-png-")
atexit.register(shutil.rmtree, TMP, True)
started = time.perf_counter()
rng = np.random.default_rng(12345)
LEVELS = [level for level in (native.SSE2, native.SSE41, native.AVX2) if level <= native.cpu_level()]
NAMES = {native.SSE2: "SSE2", native.SSE41: "SSE4.1", native.AVX2: "AVX2"}
WHITE, BLACK, PAPER = (255, 255, 255), (0, 0, 0), (250, 235, 190)
decodes = 0


def tmp(name):
    return os.path.join(TMP, name)


def raises(kind, work, *args, **kw):
    try:
        work(*args, **kw)
    except kind as exc:
        return exc
    raise AssertionError(f"{getattr(work, '__name__', work)} did not raise {kind.__name__}")


# -- a PNG writer for every kind of PNG -----------------------------------------

CHANNELS = {0: 1, 2: 3, 3: 1, 4: 2, 6: 4}
ADAM7 = [(0, 0, 8, 8), (4, 0, 8, 8), (0, 4, 4, 8), (2, 0, 4, 4), (0, 2, 2, 4), (1, 0, 2, 2), (0, 1, 1, 2)]  # xs, ys, dx, dy
FORMATS = [(0, 1), (0, 2), (0, 4), (0, 8), (0, 16), (2, 8), (2, 16), (3, 1), (3, 2), (3, 4), (3, 8),
           (4, 8), (4, 16), (6, 8), (6, 16)]


def chunk(tag, data):
    return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(data, zlib.crc32(tag)))


def pack_rows(samples, bd):
    """(h, w, c) samples -> (h, row bytes) uint8, as a PNG stores them."""
    h, w, c = samples.shape
    if bd == 16:
        return np.ascontiguousarray(samples.astype(">u2").reshape(h, w * c)).view(np.uint8).reshape(h, -1)
    if bd == 8:
        return samples.astype(np.uint8).reshape(h, w * c)
    per = 8 // bd
    s = np.concatenate([samples.reshape(h, w).astype(np.uint8), np.zeros((h, (-w) % per), np.uint8)], 1)
    s = s.reshape(h, -1, per)
    out = np.zeros(s.shape[:2], np.uint8)
    for i in range(per):
        out |= s[:, :, i] << (8 - bd * (i + 1))
    return out


def filter_rows(rows, bpp, filt):
    """Apply PNG's row filters (one kind, or 'mix': a random one per row)."""
    h, rb = rows.shape
    r = rows.astype(np.int16)
    left, up, ul = np.zeros_like(r), np.zeros_like(r), np.zeros_like(r)
    if rb > bpp:
        left[:, bpp:] = r[:, :-bpp]
        ul[1:, bpp:] = r[:-1, :-bpp]
    up[1:] = r[:-1]
    pa, pb, pc = np.abs(up - ul), np.abs(left - ul), np.abs(left + up - 2 * ul)
    paeth = np.where((pa <= pb) & (pa <= pc), left, np.where(pb <= pc, up, ul))
    variants = [r, r - left, r - up, r - ((left + up) >> 1), r - paeth]
    types = rng.integers(0, 5, h) if filt == "mix" else np.full(h, filt)
    out = np.empty((h, rb + 1), np.uint8)
    out[:, 0] = types
    for t in range(5):
        out[types == t, 1:] = (variants[t][types == t] & 255).astype(np.uint8)
    return out.tobytes()


def make_png(samples, ct, bd, interlace=0, filt="mix", level=6, idat=None, plte=None, trns=None, extra=(),
             strategy=zlib.Z_DEFAULT_STRATEGY, flush_every=0):
    h, w, c = samples.shape
    assert c == CHANNELS[ct]
    bpp = max(1, c * bd // 8)
    if interlace:
        raw = b"".join(filter_rows(pack_rows(samples[ys::dy, xs::dx], bd), bpp, filt)
                       for xs, ys, dx, dy in ADAM7 if h > ys and w > xs)
    else:
        raw = filter_rows(pack_rows(samples, bd), bpp, filt)
    co = zlib.compressobj(level, zlib.DEFLATED, 15, 8, strategy)
    if flush_every:
        z = b"".join(co.compress(raw[i:i + flush_every]) + co.flush(zlib.Z_SYNC_FLUSH)
                     for i in range(0, len(raw), flush_every)) + co.flush()
    else:
        z = co.compress(raw) + co.flush()
    out = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, bd, ct, 0, 0, interlace))
    out += b"".join(chunk(tag, data) for tag, data in extra)
    if plte is not None:
        out += chunk(b"PLTE", np.asarray(plte, np.uint8).tobytes())
    if trns is not None:
        out += chunk(b"tRNS", bytes(trns))
    step = idat or len(z)
    out += b"".join(chunk(b"IDAT", z[i:i + step]) for i in range(0, len(z), step))
    return out + chunk(b"IEND", b"")


def expected_rgb(samples, ct, bd, plte=None, trns=None, page=WHITE):
    """What the decoder must give: 16-bit samples keep their high byte, low-bit grey is
    stretched to 0..255, and colour at opacity a lies over the page: (c*a + page*(255-a) + 127) // 255."""
    s = samples.astype(np.uint32)
    page = np.array(page, np.uint32)

    def to8(v):
        return v >> 8 if bd == 16 else v if bd == 8 else v * 255 // ((1 << bd) - 1)

    def over(colour, alpha):
        return (colour * alpha + page * (255 - alpha) + 127) // 255

    if ct == 0:
        g = to8(s[:, :, 0])
        rgb = np.stack([g, g, g], 2)
        if trns is not None:
            key = struct.unpack(">H", bytes(trns[:2]))[0] & ((1 << bd) - 1)
            rgb = np.where((s[:, :, 0] == key)[:, :, None], page, rgb)
    elif ct == 2:
        rgb = to8(s)
        if trns is not None:
            key = np.array(struct.unpack(">HHH", bytes(trns[:6])), np.uint32) & ((1 << bd) - 1)
            rgb = np.where((s == key).all(2)[:, :, None], page, rgb)
    elif ct == 3:
        pal = np.zeros((256, 3), np.uint32)
        p = np.asarray(plte, np.uint32).reshape(-1, 3)
        pal[:len(p)] = p
        alpha = np.full(256, 255, np.uint32)
        if trns is not None:
            t = np.frombuffer(bytes(trns), np.uint8)
            alpha[:len(t)] = t
        idx = s[:, :, 0]
        rgb = over(pal[idx], alpha[idx][:, :, None])
    elif ct == 4:
        g = to8(s[:, :, 0])
        rgb = over(np.stack([g, g, g], 2), to8(s[:, :, 1:2]))
    else:
        rgb = over(to8(s[:, :, :3]), to8(s[:, :, 3:4]))
    return rgb.astype(np.uint8)


def random_samples(h, w, ct, bd, smooth=False):
    c = CHANNELS[ct]
    hi = 1 << bd
    if smooth:      # gradients plus a little noise: compressible, long matches
        y, x = np.mgrid[0:h, 0:w]
        s = (np.stack([(x * (k + 1) + y * (3 - k)) for k in range(c)], 2) // 3 + rng.integers(0, 3, (h, w, c))) % hi
    else:
        s = rng.integers(0, hi, (h, w, c))
    if ct in (4, 6):    # fully opaque and fully clear are common
        a = s[:, :, -1]
        r = rng.random((h, w))
        a[r < 0.3] = hi - 1
        a[r > 0.8] = 0
    return s.astype(np.uint16 if bd == 16 else np.uint8)


def palette_for(ct, bd):
    return rng.integers(0, 256, (1 << bd, 3)) if ct == 3 else None


# -- the two referees -----------------------------------------------------------------

def over_page(rgba, page):
    rgba = rgba.astype(np.uint32)
    a = rgba[:, :, 3:4]
    return ((rgba[:, :, :3] * a + np.array(page, np.uint32) * (255 - a) + 127) // 255).astype(np.uint8)


def pillow_rgb(data, page):
    """Pillow's reading laid over the page; None where Pillow's own reading is not the
    standard's (it compares a colour key at the wrong scale in 16-bit files)."""
    im = Image.open(io.BytesIO(data))
    im.load()
    if im.mode in ("I;16", "I;16B", "I"):
        if "transparency" in im.info:
            return None
        g = (np.asarray(im).astype(np.uint32) >> 8).astype(np.uint8)
        return np.stack([g, g, g], 2)
    return over_page(np.asarray(im.convert("RGBA")), page)


def vips_rgb(data, page):
    """libvips' reading (libspng or libpng underneath) laid over the page."""
    im = pyvips.Image.new_from_buffer(data, "")
    a = np.ndarray(buffer=im.write_to_memory(), dtype=np.uint16 if im.format == "ushort" else np.uint8,
                   shape=(im.height, im.width, im.bands)).astype(np.uint32)
    if im.format == "ushort":
        a = a >> 8
    if im.bands in (2, 4):
        colour, alpha = a[:, :, :-1], a[:, :, -1:]
        a = (colour * alpha + np.array(page, np.uint32)[:colour.shape[2]] * (255 - alpha) + 127) // 255
    if a.shape[2] == 1:
        a = np.repeat(a, 3, 2)
    return a.astype(np.uint8)


# -- decoding ----------------------------------------------------------------------------

# name: (threads, {knob: value}); see dfv_png_tune in native/src/png/read/mod.rs
MODES = {
    "one thread": (1, {}),
    "one thread, tiny segments": (1, {5: 128, 3: 4096}),
    "pieces of 256 bytes": (4, {4: 1, 0: 256, 2: 1 << 20, 3: 8192}),
    "pieces of 4 KiB": (6, {4: 1, 0: 4096, 2: 1 << 20, 3: 65536}),
    "pieces capped at 40 kB": (3, {4: 1, 0: 2048, 2: 40000, 3: 20000}),
    "automatic": (0, {4: 1}),
}
FAST = ["one thread", "pieces of 256 bytes"]
EVERY = list(MODES)


def set_mode(name):
    for key in range(7):
        native._png_tune(key, 0)
    for key, value in MODES[name][1].items():
        native._png_tune(key, value)
    return MODES[name][0]


def decode(source, page=WHITE, threads=0, **kw):
    """The picture, the way the app would call for it."""
    global decodes
    info = native.png_probe(source)
    assert info is not None, "png_probe did not take the file"
    out = np.empty((info["height"], info["width"], 3), np.uint8)
    result = native.png_decode(source, out, page=page, threads=threads, **kw)
    assert result == {"rows": info["height"], "warning": None}, result
    decodes += 1
    return out


refereed = {"Pillow": 0, "libvips": 0}


def check(label, data, samples, ct, bd, plte=None, trns=None, modes=FAST, referee=True):
    """Decode `data` in each mode over white and over a colour; the pixels must be the
    generator's, and (decoded over black, where the two can be asked) Pillow's or libvips'."""
    for page in (WHITE, PAPER):
        want = expected_rgb(samples, ct, bd, plte, trns, page)
        for mode in modes:
            got = decode(data, page, set_mode(mode))
            assert np.array_equal(got, want), f"{label}, {mode}, page {page}: wrong pixels"
    if referee:
        got = decode(data, BLACK, set_mode(modes[0]))
        if np.array_equal(pillow_rgb(data, BLACK), got):
            refereed["Pillow"] += 1
        else:
            # Pillow scales a colour key wrongly in low-bit grey and 16-bit files: libvips decides there.
            assert trns is not None and np.array_equal(vips_rgb(data, BLACK), got), f"{label}: not what Pillow or libvips read"
            refereed["libvips"] += 1


try:
    # -- 1. every format, odd sizes, interlaced or not, with and without transparency ------------
    SIZES = [(1, 1), (1, 9), (9, 1), (5, 7), (17, 33), (64, 64), (77, 131)]
    for (ct, bd), (h, w), il in itertools.product(FORMATS, SIZES, (0, 1)):
        s = random_samples(h, w, ct, bd, smooth=bool(rng.integers(0, 2)))
        plte, variants = palette_for(ct, bd), [None]
        if ct == 3:
            n = 1 << bd
            variants = [None, bytes(rng.integers(0, 256, n).astype(np.uint8)),
                        bytes(rng.integers(0, 256, max(1, n // 2)).astype(np.uint8))]
        elif ct == 0:
            variants = [None, int(s[0, 0, 0]).to_bytes(2, "big")]
        elif ct == 2:
            variants = [None, b"".join(int(v).to_bytes(2, "big") for v in s[0, 0])]
        trns = variants[int(rng.integers(len(variants)))]
        data = make_png(s, ct, bd, interlace=il, level=int(rng.choice([0, 1, 6, 9])), plte=plte, trns=trns)
        check(f"type {ct} depth {bd}, {w}x{h}, interlace {il}, tRNS {trns is not None}", data, s, ct, bd, plte, trns)
    print(f"png decode: {len(FORMATS)} formats x {len(SIZES)} sizes, plain and interlaced, with tRNS: "
          f"exact over white and a colour; over black the same as Pillow ({refereed['Pillow']}) "
          f"or libvips ({refereed['libvips']})")

    # -- 2. each filter alone on rows long enough for the vector code, at every CPU level ---------
    cases = []
    for (ct, bd), filt in itertools.product(FORMATS, (0, 1, 2, 3, 4)):
        s = random_samples(23, 211, ct, bd, smooth=True)
        plte = palette_for(ct, bd)
        trns = bytes(rng.integers(0, 256, 1 << bd).astype(np.uint8)) if ct == 3 else None
        cases.append((f"filter {filt}, type {ct} depth {bd}", make_png(s, ct, bd, filt=filt, plte=plte, trns=trns),
                      [expected_rgb(s, ct, bd, plte, trns, page) for page in (WHITE, PAPER, (40, 40, 40))]))
    set_mode("one thread")
    try:
        for level in LEVELS:
            assert native.set_cpu_limit(level) == level
            for label, data, wanted in cases:
                for page, want in zip((WHITE, PAPER, (40, 40, 40)), wanted):
                    assert np.array_equal(decode(data, page, 1), want), f"{label} at {NAMES[level]}, page {page}"
    finally:
        native.set_cpu_limit(0)
    print(f"png decode: every filter with every format, the same at {', '.join(NAMES[v] for v in LEVELS)}")

    # -- 3. the ways a zlib stream and its IDAT chunks can be laid out, in pieces of every size ----
    for ct, bd in [(2, 8), (6, 8), (3, 8), (2, 16)]:
        s = random_samples(201, 317, ct, bd, smooth=ct != 6)
        plte = palette_for(ct, bd)
        for (level, strategy, flush), idat in itertools.product(
                [(0, 0, 0), (1, 0, 0), (9, 0, 0), (6, zlib.Z_FIXED, 0), (6, zlib.Z_HUFFMAN_ONLY, 0), (6, zlib.Z_RLE, 0),
                 (6, 0, 5000), (1, 0, 300), (0, 0, 70000)], (None, 7, 8192)):
            if idat == 7 and level != 6:
                continue
            data = make_png(s, ct, bd, level=level, idat=idat, plte=plte, strategy=strategy, flush_every=flush)
            want = expected_rgb(s, ct, bd, plte)
            for mode in EVERY:
                assert np.array_equal(decode(data, WHITE, set_mode(mode)), want), \
                    f"type {ct} depth {bd}, level {level} strategy {strategy} flush {flush} IDAT {idat}, {mode}"
    print("png decode: stored, fixed, Huffman-only, RLE and flushed streams, IDAT chunks from 7 bytes up, "
          "on one thread and in pieces of 256 bytes to 1 MiB")

    # -- 4. pictures big enough for the many-thread path as the app gets it (nothing tuned) -----------
    set_mode("one thread")
    ahead = 0
    for ct, bd, h, w, il, smooth, level in [(2, 8, 1500, 2100, 0, True, 6), (6, 8, 1201, 1803, 0, True, 6),
                                            (2, 8, 1100, 1700, 1, False, 1), (0, 16, 1500, 1900, 0, True, 9)]:
        s = random_samples(h, w, ct, bd, smooth=smooth)
        data = make_png(s, ct, bd, interlace=il, level=level)
        want = expected_rgb(s, ct, bd)
        assert np.array_equal(decode(data, WHITE, 1), want), f"big type {ct}: one thread"
        assert native._png_decode_units() == 0
        for threads in (0, 2, 64):
            assert np.array_equal(decode(data, WHITE, threads), want), f"big type {ct}: {threads} threads"
            ahead += native._png_decode_units()
        assert np.array_equal(pillow_rgb(data, WHITE), want), f"big type {ct}: not what Pillow reads"
    assert ahead > 0 or native.pool_threads() < 4, "no stream was unpacked in pieces"
    print(f"png decode: 2 to 4 megapixel files on 1, 2 and all threads ({ahead} pieces unpacked ahead)")

    # -- 5. files other programs wrote ------------------------------------------------------------
    for mode, arr in [("RGB", rng.integers(0, 256, (211, 307, 3), dtype=np.uint8)),
                      ("RGBA", rng.integers(0, 256, (211, 307, 4), dtype=np.uint8)),
                      ("L", rng.integers(0, 256, (211, 307), dtype=np.uint8)),
                      ("LA", rng.integers(0, 256, (211, 307, 2), dtype=np.uint8)),
                      ("P", rng.integers(0, 256, (211, 307), dtype=np.uint8)),
                      ("1", rng.integers(0, 2, (211, 307), dtype=np.uint8) * 255)]:
        im = Image.fromarray(arr).convert("1") if mode == "1" else Image.fromarray(arr, mode)
        if mode == "P":
            im.putpalette(bytes(rng.integers(0, 256, 768).astype(np.uint8)))
            im.info["transparency"] = bytes(rng.integers(0, 256, 256).astype(np.uint8))
        for kw in ({}, {"optimize": True}, {"compress_level": 1}):
            b = io.BytesIO()
            im.save(b, "PNG", **kw)
            data = b.getvalue()
            for page in (WHITE, PAPER):
                for mode_name in ("one thread", "pieces of 4 KiB"):
                    assert np.array_equal(decode(data, page, set_mode(mode_name)), pillow_rgb(data, page)), \
                        f"a Pillow {mode} file {kw}, {mode_name}"
    for arr in [rng.integers(0, 65536, (120, 200, 3), dtype=np.uint16), rng.integers(0, 65536, (120, 200, 4), dtype=np.uint16),
                rng.integers(0, 65536, (120, 200), dtype=np.uint16), rng.integers(0, 256, (120, 200, 4), dtype=np.uint8)]:
        data = imagecodecs.png_encode(arr)      # libpng itself
        for mode_name in ("one thread", "pieces of 4 KiB"):
            assert np.array_equal(decode(data, PAPER, set_mode(mode_name)), vips_rgb(data, PAPER)), \
                f"a libpng file of {arr.dtype} {arr.shape}, {mode_name}"
    vips_file = pyvips.Image.new_from_array(rng.integers(0, 256, (300, 400, 3), dtype=np.uint8)).pngsave_buffer(interlace=True)
    assert np.array_equal(decode(vips_file, WHITE, set_mode("automatic")), vips_rgb(vips_file, WHITE))
    print("png decode: files written by Pillow, libpng (imagecodecs) and libvips read as those programs read them")

    # -- 6. the probe ------------------------------------------------------------------------------
    set_mode("one thread")
    icc = bytes(rng.integers(0, 256, 70000).astype(np.uint8)) + b"\0" * 50000
    s = random_samples(40, 50, 2, 8)
    extra = [(b"gAMA", (45455).to_bytes(4, "big")), (b"sRGB", b"\1"), (b"iCCP", b"test profile\0\0" + zlib.compress(icc, 9)),
             (b"pHYs", (11811).to_bytes(4, "big") + (11812).to_bytes(4, "big") + b"\1"), (b"tEXt", b"Comment\0hello" * 100)]
    data = make_png(s, 2, 8, extra=extra)
    want_info = {"width": 50, "height": 40, "bit_depth": 8, "color_type": 2, "interlace": False, "alpha": False,
                 "ppi": 11811 * 0.0254, "phys": (11811, 11812, 1), "srgb": 1, "gamma": 0.45455, "icc": icc}
    unicode_path = tmp("déep fïeld 星雲 \U0001F30C.png")
    with open(unicode_path, "wb") as fh:
        fh.write(data)
    with open(unicode_path, "rb") as fh, mmap.mmap(fh.fileno(), 0, access=mmap.ACCESS_READ) as mapped:
        for name, source in (("a path", unicode_path), ("bytes", data), ("a bytearray", bytearray(data)),
                             ("a memoryview", memoryview(data)), ("an mmap", mapped)):
            assert native.png_probe(source) == want_info, f"probe of {name}: {native.png_probe(source)}"
            assert np.array_equal(decode(source), expected_rgb(s, 2, 8)), f"decode of {name}"
    os.remove(unicode_path)       # nothing holds the file open any more
    plain = native.png_probe(make_png(random_samples(3, 4, 6, 16), 6, 16, interlace=1))
    assert plain == {"width": 4, "height": 3, "bit_depth": 16, "color_type": 6, "interlace": True, "alpha": True,
                     "ppi": None, "phys": None, "srgb": None, "gamma": None, "icc": None}, plain
    keyed = make_png(random_samples(3, 4, 0, 8), 0, 8, trns=b"\0\7", extra=[(b"pHYs", struct.pack(">IIB", 72, 72, 0))])
    assert (native.png_probe(keyed)["alpha"], native.png_probe(keyed)["ppi"], native.png_probe(keyed)["phys"]) == (True, None, (72, 72, 0))
    # Profiles that are not to be trusted: damaged, cut off, or a decompression bomb.
    bomb = zlib.compress(bytes(native.PNG_ICC_MAX + 1), 9)
    for name, packed in (("damaged", b"\x78\x9c" + bytes(range(40))), ("cut off", zlib.compress(icc, 9)[:-20]), ("a bomb", bomb)):
        info = native.png_probe(make_png(s, 2, 8, extra=[(b"iCCP", b"x\0\0" + packed)]))
        assert info is not None and info["icc"] is None and info["width"] == 50, f"an ICC profile that is {name}"
    # Not PNGs: None, never an exception.
    for name, junk in (("empty", b""), ("a JPEG", b"\xff\xd8\xff\xe0" + bytes(100)), ("a cut header", data[:20]),
                       ("zero width", data[:16] + bytes(4) + data[20:]), ("depth 3", data[:24] + b"\3" + data[25:])):
        assert native.png_probe(junk) is None, f"probe took {name}"
    assert native.png_probe(tmp("missing.png")) is None and native.png_probe(TMP) is None and native.png_probe(None) is None
    print("png probe: size, format, resolution, sRGB, gamma and ICC from paths (Unicode too), bytes and mmaps; "
          "bad profiles and non-PNGs refused")

    # -- 7. where the pixels go ------------------------------------------------------------------
    want = expected_rgb(s, 2, 8)
    sheet = np.full((60, 80, 3), 0xA5, np.uint8)
    for mode in ("one thread", "pieces of 256 bytes"):
        sheet[:] = 0xA5
        native.png_decode(data, sheet[10:50, 20:70], threads=set_mode(mode))     # a view into a bigger picture
        assert np.array_equal(sheet[10:50, 20:70], want)
        sheet[10:50, 20:70] = 0xA5
        assert (sheet == 0xA5).all(), f"{mode}: pixels outside the view were touched"
    out = np.full((40, 50, 3), 7, np.uint8)
    for wrong in (np.empty((40, 51, 3), np.uint8), np.empty((39, 50, 3), np.uint8), np.empty((40, 50, 4), np.uint8),
                  np.empty((40, 50, 3), np.uint16), np.empty((40, 50), np.uint8), out[::-1], out[:, ::-1], None,
                  np.empty((0, 50, 3), np.uint8)):
        exc = raises(ValueError, native.png_decode, data, wrong)
        assert not isinstance(exc, native.PngError), f"a wrong buffer was blamed on the file: {exc}"
    frozen = np.empty((40, 50, 3), np.uint8)
    frozen.flags.writeable = False
    raises(ValueError, native.png_decode, data, frozen)
    for page in ((0, 0), (256, 0, 0), (-1, 0, 0), "white"):
        raises((ValueError, TypeError), native.png_decode, data, out, page=page)
    assert (out == 7).all(), "a refused call wrote pixels"
    saved = native.extras
    native.extras = False       # as with a DLL from before these functions
    try:
        raises(RuntimeError, native.png_decode, data, out)
        raises(RuntimeError, native.png_probe, data)
    finally:
        native.extras = saved
    print("png decode: views with rows far apart are filled and nothing else is touched; wrong buffers are refused")

    # -- 8. bands, cancelling, errors in the callback ------------------------------------------------
    s = random_samples(1000, 1200, 2, 8, smooth=True)
    data = make_png(s, 2, 8)
    want = expected_rgb(s, 2, 8)
    main = threading.get_ident()
    for mode in ("one thread", "pieces of 4 KiB", "automatic"):
        threads = set_mode(mode)
        seen, wrong = [], []
        out = np.zeros((1000, 1200, 3), np.uint8)

        def on_band(y0, y1):
            seen.append((y0, y1))
            if threading.get_ident() != main or not np.array_equal(out[y0:y1], want[y0:y1]):
                wrong.append((y0, y1))

        native.png_decode(data, out, threads=threads, band_rows=128, on_band=on_band)
        assert seen == [(y, min(y + 128, 1000)) for y in range(0, 1000, 128)] and not wrong, (mode, seen[:3], wrong[:3])
        seen.clear()
        native.png_decode(data, out, threads=threads, band_rows=0, on_band=on_band)
        assert seen == [(0, 1000)] and not wrong
        # Cancelled from the callback's thread after 300 rows: those rows are there.
        stop = threading.Event()
        out[:] = 0
        exc = raises(formats.Cancelled, native.png_decode, data, out, threads=threads, band_rows=100,
                     on_band=lambda y0, y1: stop.set() if y1 >= 300 else None, cancel=stop)
        assert 300 <= exc.rows <= 302 and np.array_equal(out[:exc.rows], want[:exc.rows]), (mode, exc.rows)
        assert not out[400:].any(), f"{mode}: decoding went on long after the cancel"
        # An error in the callback comes out as itself.

        def broken(y0, y1):
            raise KeyError("from the callback")

        assert "from the callback" in str(raises(KeyError, native.png_decode, data, out, threads=threads, on_band=broken))
    stop = threading.Event()
    stop.set()
    out[:] = 9
    assert raises(formats.Cancelled, native.png_decode, data, out, cancel=stop) is not None and (out == 9).all()
    # Interlaced: the bands come during the last pass and cover every row once.
    si = random_samples(301, 400, 6, 8, smooth=True)
    datai = make_png(si, 6, 8, interlace=1)
    for mode in ("one thread", "pieces of 4 KiB"):
        seen = []
        decode(datai, WHITE, set_mode(mode), band_rows=64, on_band=lambda y0, y1: seen.append((y0, y1)))
        assert [y for a, b in seen for y in range(a, b)] == list(range(301)), (mode, seen[:4])
    # A big interlaced file has no finished rows for a long while: the DLL still asks, about
    # every 20 ms, whether to go on. (Every row Paeth-filtered noise, stored uncompressed:
    # quick to make, slow enough to undo.)
    set_mode("one thread")
    slow_h, slow_w = 5000, 8000
    noise = rng.integers(0, 256, slow_w * 3, dtype=np.uint8)
    raw = b"".join(np.tile(np.concatenate(([np.uint8(4)], noise[:len(range(xs, slow_w, dx)) * 3])),
                           len(range(ys, slow_h, dy))).tobytes() for xs, ys, dx, dy in ADAM7)
    packed = zlib.compress(raw, 0)
    slow = (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", slow_w, slow_h, 8, 2, 0, 0, 1))
            + chunk(b"IDAT", packed) + chunk(b"IEND", b""))
    del raw, packed
    out = np.empty((slow_h, slow_w, 3), np.uint8)

    class Asked:
        """A cancel event that says yes the `limit`-th time it is asked."""
        def __init__(self, limit):
            self.asked, self.limit = 0, limit

        def is_set(self):
            self.asked += 1
            return self.asked >= self.limit

    for threads in (1, 0):
        listener = Asked(1 << 30)
        assert native.png_decode(slow, out, threads=threads, band_rows=0, cancel=listener)["rows"] == slow_h
        assert listener.asked >= 3, f"{threads} threads: asked only {listener.asked} times in a long decode"
        stopper = Asked(2)      # once before the call, once at the DLL's first question
        exc = raises(formats.Cancelled, native.png_decode, slow, out, threads=threads, band_rows=0, cancel=stopper)
        assert exc.rows == 0 and stopper.asked == 2, (threads, exc.rows, stopper.asked)
    del slow, out
    print("png decode: bands arrive in order on the calling thread with their pixels final; cancel and "
          "callback errors stop the work, also while an interlaced file has no finished rows")

    # -- 9. damaged and cut-off files --------------------------------------------------------------
    GUARD = 4096
    bases = []
    for ct, bd, h, w, il, smooth, level, flush in [
            (2, 8, 40, 60, 0, True, 6, 0), (6, 8, 33, 47, 1, False, 6, 0), (3, 4, 50, 70, 0, False, 9, 0),
            (0, 16, 30, 40, 1, True, 1, 0), (4, 8, 64, 64, 0, True, 0, 0), (0, 1, 100, 300, 0, False, 6, 0),
            (2, 8, 400, 600, 0, True, 6, 0), (6, 8, 300, 500, 0, True, 6, 3000), (2, 8, 300, 400, 0, False, 6, 0),
            (2, 16, 200, 300, 1, True, 6, 0)]:
        s = random_samples(h, w, ct, bd, smooth=smooth)
        plte = palette_for(ct, bd)
        data = make_png(s, ct, bd, interlace=il, level=level, plte=plte, flush_every=flush,
                        filt=("mix" if len(bases) % 3 else 4), idat=int(rng.choice([0, 0, 50, 4096])) or None)
        bases.append((data, expected_rgb(s, ct, bd, plte)))
    outcomes = {"good": 0, "warned": 0, "refused": 0, "not a PNG any more": 0}
    for it in range(700):
        data, want = bases[int(rng.integers(len(bases)))]
        b = bytearray(data)
        kind = int(rng.integers(0, 7))
        idat_at = data.find(b"IDAT")
        if kind == 0:       # cut off anywhere
            b = b[:int(rng.integers(0, len(b)))]
        elif kind == 1:     # flip bytes anywhere
            for _ in range(int(rng.integers(1, 4))):
                b[int(rng.integers(len(b)))] ^= int(rng.integers(1, 256))
        elif kind == 2:     # flip bits inside the compressed data
            for _ in range(int(rng.integers(1, 6))):
                b[int(rng.integers(idat_at + 4, len(b)))] ^= 1 << int(rng.integers(8))
        elif kind == 3:     # overwrite a stretch
            a, n = int(rng.integers(8, len(b))), int(rng.integers(1, 2000))
            fill = bytes(rng.integers(0, 256, n, dtype=np.uint8)) if rng.integers(2) else bytes([int(rng.choice([0, 255]))]) * n
            b[a:a + n] = fill[:len(b[a:a + n])]
        elif kind == 4:     # a lying header
            field = int(rng.integers(0, 5))
            if field == 0:
                b[16:20] = struct.pack(">I", int(rng.choice([0, 1, 7, 61, 599, 601, 5000])))
            elif field == 1:
                b[20:24] = struct.pack(">I", int(rng.choice([0, 1, 7, 39, 41, 3000])))
            elif field == 2:
                b[24] = int(rng.choice([1, 2, 4, 8, 16, 3, 0]))
            elif field == 3:
                b[25] = int(rng.choice([0, 2, 3, 4, 6, 5]))
            else:
                b[28] = int(rng.choice([0, 1, 2]))
        elif kind == 5:     # drop or repeat a stretch, which moves every chunk after it
            a, n = int(rng.integers(8, len(b))), int(rng.integers(1, 300))
            if rng.integers(2):
                del b[a:a + n]
            else:
                b[a:a] = b[a:a + n]
        else:               # cut off inside the compressed data, the commonest damage
            b = b[:int(rng.integers(idat_at, len(b)))]
        b = bytes(b)
        mode = EVERY[int(rng.integers(len(EVERY)))]
        threads = set_mode(mode)
        info = native.png_probe(b)
        if info is None:
            outcomes["not a PNG any more"] += 1
            continue
        w, h = info["width"], info["height"]
        if w * h > 40_000_000:
            continue
        pad = int(rng.integers(0, 3)) * 5
        sheet = np.full((GUARD + h * (w * 3 + pad) + GUARD), 0xA5, np.uint8)
        rows = sheet[GUARD:-GUARD].reshape(h, w * 3 + pad)
        out = rows[:, :w * 3].reshape(h, w, 3)
        bands = []
        label = f"damage {it} (kind {kind}, {mode})"
        try:
            result = native.png_decode(b, out, threads=threads, band_rows=16, on_band=lambda y0, y1: bands.append((y0, y1)))
            done, failed = result["rows"], False
            assert done == h, f"{label}: no error, but {done} of {h} rows"
            outcomes["warned" if result["warning"] else "good"] += 1
            assert result["warning"] is None or "damaged" in result["warning"], result
            if result["warning"] is None:
                # no error and no complaint: the pixels must be the real ones
                assert (h, w, 3) == want.shape and np.array_equal(out, want), f"{label}: damage went unnoticed"
        except native.PngError as exc:
            done, failed = exc.rows, True
            assert str(exc).startswith(("This PNG file is", "This is not a PNG", "The PNG file could not be read")), str(exc)
            outcomes["refused"] += 1
        assert (sheet[:GUARD] == 0xA5).all() and (sheet[-GUARD:] == 0xA5).all(), f"{label}: wrote outside the buffer"
        assert (rows[:, w * 3:] == 0xA5).all(), f"{label}: wrote between the rows"
        assert 0 <= done <= h, f"{label}: {done} rows of {h}"
        told = [y for y0, y1 in bands for y in range(y0, y1)]
        assert told == list(range(len(told))) and len(told) <= done, f"{label}: bands out of order"
        assert failed or len(told) == h, f"{label}: no error, but not every row was reported"
        if kind in (0, 6) and (h, w, 3) == want.shape:
            # a cut-off file: every row counted as done is the real thing, and the cut is noticed
            assert np.array_equal(out[:done], want[:done]), f"{label}: rows counted as done are wrong"
            assert failed or result["warning"] or len(b) >= len(data) - 16, f"{label}: a cut-off file decoded without complaint"
    assert outcomes["refused"] > 200 and outcomes["good"] > 5, outcomes
    # A checksum that is wrong while the data is whole: the picture, and a warning.
    data, want = bases[6]
    bad = bytearray(data)
    bad[-16] ^= 0x40
    out = np.empty(want.shape, np.uint8)
    for mode in ("one thread", "pieces of 4 KiB"):
        result = native.png_decode(bytes(bad), out, threads=set_mode(mode))
        assert result["rows"] == 400 and "damaged" in result["warning"] and np.array_equal(out, want), result
    # The top of a file that ends early is there, and counted.
    cut = data[:len(data) * 2 // 3]
    out[:] = 0
    exc = raises(native.PngError, native.png_decode, cut, out)
    assert isinstance(exc, ValueError) and "cut short" in str(exc) and 100 < exc.rows < 400, (str(exc), exc.rows)
    assert np.array_equal(out[:exc.rows], want[:exc.rows])
    exc = raises(native.PngError, native.png_decode, tmp("missing.png"), out)
    assert exc.rows == 0 and "missing.png" in str(exc), str(exc)
    exc = raises(native.PngError, native.png_decode, b"GIF89a" + bytes(50), out)
    assert exc.rows == 0 and str(exc) == "This is not a PNG file.", str(exc)
    print(f"png decode: 700 damaged files: {outcomes['refused']} refused with their good rows counted, "
          f"{outcomes['warned']} decoded with a warning, {outcomes['good']} unharmed and exact, "
          f"{outcomes['not a PNG any more']} no longer PNGs; nothing written outside the rows")
finally:
    for key in range(7):
        native._png_tune(key, 0)
    native.set_cpu_limit(0)

# -- what the reviews of DLL 2.1 found ------------------------------------------------------------------

def rechunk(data, change, idat=4096):
    """The PNG with its zlib stream changed by `change` and every chunk summed afresh."""
    at, head, z = 8, [], b""
    while at < len(data):
        (n,), tag = struct.unpack(">I", data[at:at + 4]), data[at + 4:at + 8]
        if tag == b"IDAT":
            z += data[at + 8:at + 8 + n]
        elif tag != b"IEND":
            head.append(chunk(tag, data[at + 8:at + 8 + n]))
        at += 12 + n
    z = change(bytearray(z))
    return (data[:8] + b"".join(head) + b"".join(chunk(b"IDAT", bytes(z[i:i + idat])) for i in range(0, len(z), idat))
            + chunk(b"IEND", b""))


def warned(data, page=WHITE, threads=0):
    """(the picture, the warning) of a file that decodes to its last row."""
    info = native.png_probe(data)
    out = np.empty((info["height"], info["width"], 3), np.uint8)
    result = native.png_decode(data, out, page=page, threads=threads)
    assert result["rows"] == info["height"], result
    return out, result["warning"]


# The Adler-32 that closes the pixel data's zlib stream is compared: with every chunk's CRC
# right it is the one thing that tells bytes changed before the chunks were made.
samples = random_samples(700, 900, 2, 8, smooth=True)
want = expected_rgb(samples, 2, 8)
for level, big in ((6, True), (0, True), (6, False)):
    s = samples if big else samples[:60, :80]
    w = want if big else want[:60, :80]
    good = make_png(s, 2, 8, level=level, filt=0 if level == 0 else "mix")
    for mode in EVERY:
        threads = set_mode(mode)
        ok_px, warning = warned(rechunk(good, lambda z: z), threads=threads)
        assert warning is None and np.array_equal(ok_px, w), f"[{mode}] an untouched stream"
        for what, change in (("a wrong Adler-32", lambda z: z[:-1] + bytes([z[-1] ^ 1])),
                             ("no Adler-32", lambda z: z[:-4]),
                             ("half an Adler-32", lambda z: z[:-2])):
            got, warning = warned(rechunk(good, change), threads=threads)
            assert warning and "damaged" in warning, f"[{mode}] {what} at level {level}: no warning"
            assert np.array_equal(got, w), f"[{mode}] {what}: the picture is whole all the same"
        if level == 0:      # stored: a pixel byte changed in the stream itself
            def poke(z):
                z[2 + 5 + (len(z) - 11) // 2] ^= 0x20
                return z
            got, warning = warned(rechunk(good, poke), threads=threads)
            assert warning and not np.array_equal(got, w), f"[{mode}] a changed pixel went unnoticed"
for key in range(7):
    native._png_tune(key, 0)

# A chunk name hit by one bit: the chunk is skipped as unknown, but not without a word.
keyed = make_png(samples[:40, :50], 2, 8, trns=struct.pack(">HHH", *samples[3, 3]))
plain = expected_rgb(samples[:40, :50], 2, 8)
with_key = expected_rgb(samples[:40, :50], 2, 8, trns=struct.pack(">HHH", *samples[3, 3]))
assert not np.array_equal(plain, with_key)
name = keyed.index(b"tRNS")
for bit in range(32):
    bad = bytearray(keyed)
    bad[name + bit // 8] ^= 1 << (bit % 8)
    got, warning = warned(bytes(bad))
    assert warning and np.array_equal(got, plain), f"bit {bit} of the name tRNS: {warning!r}"
got, warning = warned(keyed)
assert warning is None and np.array_equal(got, with_key)
unknown = make_png(samples[:40, :50], 2, 8, extra=[(b"tEXt", b"Comment\0hello"), (b"zzZz", b""), (b"prVt", bytes(70000))])
got, warning = warned(unknown)
assert warning is None and np.array_equal(got, plain), "unknown chunks, rightly summed, are no damage"
bad = bytearray(unknown)
bad[unknown.index(b"prVt") + 4 + 5000] ^= 1
assert warned(bytes(bad))[1], "an unknown chunk that fails its checksum is damage"

# A tRNS chunk of a size its colour type does not allow is not a colour key.
grey = random_samples(30, 40, 0, 8)
grey[5:9, 5:9] = 200
agreed = 0
for ct, s, good_key, sizes in ((0, grey, b"\0\xc8", (1, 3, 4, 256)),
                               (2, samples[:30, :40], struct.pack(">HHH", *samples[3, 3]), (2, 5, 7, 8))):
    plain = expected_rgb(s, ct, 8, page=(250, 5, 120))
    with_key = expected_rgb(s, ct, 8, trns=good_key, page=(250, 5, 120))
    assert not np.array_equal(plain, with_key)
    for size in sizes:
        junk = bytes(200 if i % 2 else 0 for i in range(size))
        alone = make_png(s, ct, 8, extra=[(b"tRNS", junk)])
        assert native.png_probe(alone)["alpha"] is False, f"type {ct}: a tRNS of {size} bytes is no alpha"
        got, warning = warned(alone, page=(250, 5, 120))
        assert warning is None and np.array_equal(got, plain), f"type {ct}: a tRNS of {size} bytes was used as a colour key"
        # libvips (libspng or libpng underneath) is the referee: both ignore such a chunk.
        # (Pillow takes the first two bytes of whatever it finds for a key.)
        try:
            theirs = vips_rgb(alone, (250, 5, 120))
        except pyvips.Error:
            theirs = None               # a build that refuses the file outright
        assert theirs is None or np.array_equal(theirs, got), f"type {ct}, tRNS of {size} bytes: libvips sees another picture"
        agreed += theirs is not None
        then_good = make_png(s, ct, 8, extra=[(b"tRNS", junk), (b"tRNS", good_key)])
        assert native.png_probe(then_good)["alpha"] is True
        assert np.array_equal(warned(then_good, page=(250, 5, 120))[0], with_key), "the good tRNS after a bad one counts"
    two = make_png(s, ct, 8, extra=[(b"tRNS", good_key), (b"tRNS", bytes(len(good_key)))])
    assert np.array_equal(warned(two, page=(250, 5, 120))[0], with_key), "of two that fit, the first counts"

# A header that promises rows no file this short can unpack to: cut short, found at once.
for interlace in (0, 1):
    small = make_png(samples[:4, :4], 2, 8)
    wide = small[:8] + chunk(b"IHDR", struct.pack(">IIBBBBB", 600_000, 1, 16, 6, 0, 0, interlace)) + small[33:]
    assert native.png_probe(wide)["width"] == 600_000
    out = np.full((1, 600_000, 3), 7, np.uint8)
    t = time.perf_counter()
    exc = raises(native.PngError, native.png_decode, wide, out)
    assert exc.rows == 0 and (out == 7).all() and time.perf_counter() - t < 1, f"rows the file cannot hold: {exc}"
flat = make_png(np.zeros((3, 90_000, 4), np.uint16), 6, 16, filt=0, level=9)
assert len(flat) < 4000
got, warning = warned(flat, page=(1, 2, 3))
assert warning is None and (got == (1, 2, 3)).all(), "rows that really are that flat still decode"
assert agreed >= 4, f"libvips refereed only {agreed} of the files with a wrong tRNS"
print("png decode: the stream's own Adler-32 is compared (wrong, missing or cut: a warning and every row); a chunk "
      "name hit by one bit warns; a tRNS of the wrong size is no colour key; rows wider than the file could "
      "unpack to are refused at once")

print(f"test_native_png: all passed in {time.perf_counter() - started:.1f} s ({decodes} whole decodes)")
