"""DFV against the other programs of a system, on that system (P6-N2, docs/PHASE6_DESIGN.md 1.2 and 7.3);
.github/workflows/speed.yml runs it on GitHub's machines. No window opens.

    python bench/ci/speed.py run --app dfv_app --bench engine_bench --out speed.json [--name macos-26] [--minutes 25]
                                 [--libs DIR] [--size 6000x4000 --many 100 --rounds 7]     (smaller, to try it)
    python bench/ci/speed.py join speed-*.json      what two jobs on one system say together, as 1.2 wants it

Opening: the time inside a process that has decoded the file once before, from the file's name to all pixels in memory.
DFV's is engine_bench's; the others are libraries called from this script (`decode`, below) or dwebp's own clock. None
of them writes a file: these are decoders, not converters.
Converting: from the start of a program to its end, everybody the same way, a file in and a file out.
Every round runs each of a row's programs once, every other round in the opposite order; round 0 isn't counted, and in
it every result is opened and compared with the picture that was made. The fastest of the others counts.
A program that isn't there or can't do a job is left out, with a line that says why ("LEFT OUT"), and its rows name it.
No row is met while one that is there failed or was timed badly in it, or while the system's own isn't there. Lines for
the reader of a log begin with "ROW ". Exit code 1 only when DFV itself failed or gave a wrong picture.
"""
import argparse
import ctypes
import ctypes.util
import glob
import json
import mmap
import os
import platform
import re
import shutil
import statistics
import subprocess
import sys
import time
import weakref

WINDOWS, MAC = sys.platform == "win32", sys.platform == "darwin"
CORES, path = os.cpu_count() or 1, os.path.join
SCREEN = 1920           # pixels across: the other libraries' first picture is one as large as a screen
AHEAD = 1 / 0.85        # (1.2, "On runners")
OWN = "sips", "ImageIO", "Windows' codecs"      # what a system always has: if one can't be had, something is wrong here

# -- the pictures ------------------------------------------------------------------------------------------------

def photo(np, w, h, seed=626):
    """Like a photograph: 1/f noise, clear edges between regions of their own colour and texture, a sensor's grain."""
    rng = np.random.default_rng(seed)
    f = np.maximum(np.hypot(np.fft.rfftfreq(w)[None, :], np.fft.fftfreq(h)[:, None]) * w, 1).astype(np.float32)

    def cloud(power):
        spectrum = np.fft.rfft2(rng.standard_normal((h, w), np.float32)) / f ** power
        c = np.fft.irfft2(spectrum, (h, w)).astype(np.float32)
        return (c - c.mean()) / c.std()
    light, fine = cloud(1.35), cloud(0.8)
    a, b = cloud(2.2) > 0.35, cloud(1.9) > 0.8
    light = 118 + 38 * light + np.where(a, 46, 0) - np.where(b, 58, 0) + fine * np.where(a, 6.0, np.where(b, 16.0, 11.0))
    red, blue = 16 * cloud(1.8) + np.where(a, 14, -4), 16 * cloud(1.8) + np.where(b, 12, -6)
    out = np.empty((h, w, 3), np.uint8)
    for i, c in enumerate((light + red, light - 0.4 * red - 0.3 * blue, light + blue)):
        out[:, :, i] = np.clip(c + 1.6 * rng.standard_normal((h, w), np.float32), 0, 255)
    return out


def make(work, w, h, many):
    """All files, with what is wrong with those that couldn't be made: {name: reason}."""
    import numpy as np
    from PIL import Image
    pixels = photo(np, w, h)
    np.save(path(work, "truth.npy"), pixels[8::16, 8::16])
    im, lacks = Image.fromarray(pixels), {}
    im.resize((375, 250), Image.Resampling.BOX).save(path(work, "truth.png"))
    for name, how in (("photo.png", dict(compress_level=6)), ("photo.jpg", dict(quality=92, subsampling=2)), ("photo422.jpg", dict(quality=92, subsampling=1)),
                      ("progressive.jpg", dict(quality=92, subsampling=2, progressive=True)), ("photo.webp", dict(quality=85, method=3)),
                      ("photo.tif", dict(compression="tiff_lzw", tiffinfo={317: 2})), ("photo.avif", dict(quality=75, speed=8))):
        try:
            im.save(path(work, name), **how)
        except Exception as e:
            lacks[name] = f"Pillow writes none: {e}"
    heic, png, said = path(work, "photo.heic"), path(work, "photo.png"), "neither sips nor heif-enc here"
    for way in (["sips", "-s", "format", "heic", "-s", "formatOptions", "80", png, "--out", heic], ["heif-enc", "-q", "80", png, "-o", heic]):
        if shutil.which(way[0]) and not good(heic):
            said = (call(way, 300)[1] or "it wrote nothing").strip()[-200:]
    if not good(heic):
        lacks["photo.heic"] = said
    os.makedirs(path(work, "many"))
    small_w, small_h = min(w, 1632), min(h, 1224)
    for i in range(many):
        x, y = (i * 397) % (w - small_w + 1), (i * 211) % (h - small_h + 1)
        small = im.crop((x, y, x + small_w, y + small_h))
        small.save(path(work, "many", f"p{i:03}.jpg"), quality=88, subsampling=2)
        if i == 0:
            small.resize((375, 250), Image.Resampling.BOX).save(path(work, "truth-many.png"))
    return lacks, (small_w, small_h)


def good(file):
    return os.path.isfile(file) and os.path.getsize(file) > 0


def call(command, limit=240):
    """(milliseconds from start to exit, what went wrong or None, what it said)"""
    t = time.perf_counter()
    try:
        r = subprocess.run(command, stdin=subprocess.DEVNULL, capture_output=True, timeout=limit, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
    except (OSError, subprocess.TimeoutExpired) as e:
        return 0, str(e), ""
    ms = (time.perf_counter() - t) * 1000
    said = (r.stdout + b"\n" + r.stderr).decode("utf-8", "replace").strip()
    return ms, None if r.returncode == 0 else f"exit code {r.returncode}: {said[-300:]}", said


# -- the others' decoders, called from here: `speed.py decode LIBRARY whole|screen TRUTH FILE...` -----------------

def library(*names):
    """The system's; else DFV_SPEED_LIBS'; else the one inside Python's Pillow or libvips wheel."""
    places = [os.environ.get("DFV_SPEED_LIBS", ""), "/opt/homebrew/lib", "/usr/local/lib"]
    places += [p for s in sys.path for p in glob.glob(path(s, "PIL", ".dylibs")) + glob.glob(path(s, "pillow.libs")) + glob.glob(path(s, "*vips*")) + [s]
               if s.endswith("-packages")]
    end = {"win32": "{}*.dll", "darwin": "lib{}.*dylib"}.get(sys.platform, "lib{}*.so*")
    found = [f for n in names for p in places if p for f in glob.glob(path(p, end.format(n))) + glob.glob(path(p, "lib" + end.format(n)))]
    found = [f for f in [ctypes.util.find_library(names[0])] if f and not WINDOWS] + found
    for f in found:
        try:
            return ctypes.CDLL(f)
        except OSError as e:
            print(f"{f}: {e}", file=sys.stderr)
    raise SystemExit(f"{found[0]} can't be loaded" if found else f"no {names[0]} library here")


def fresh(n):
    """Memory the system hasn't given yet, of the kind malloc gives: whoever fills it pays for that, as DFV does. (mmap's own default is
    shared memory: libjpeg-turbo took 6% longer to fill it on Linux.)"""
    if not WINDOWS:
        return (ctypes.c_ubyte * n).from_buffer(mmap.mmap(-1, n, flags=mmap.MAP_PRIVATE | mmap.MAP_ANONYMOUS))
    c = ctypes.CDLL("ucrtbase")
    c.malloc.argtypes, c.malloc.restype, c.free.argtypes = [ctypes.c_size_t], ctypes.c_void_p, [ctypes.c_void_p]
    where = c.malloc(n)
    out = (ctypes.c_ubyte * n).from_address(where)
    weakref.finalize(out, c.free, where)
    return out


def turbojpeg():
    lib, P, I = library("turbojpeg"), ctypes.c_void_p, ctypes.c_int
    lib.tjInitDecompress.restype = P
    lib.tjDecompressHeader3.argtypes = [P, ctypes.c_char_p, ctypes.c_ulong] + [P] * 4
    lib.tjDecompress2.argtypes = [P, ctypes.c_char_p, ctypes.c_ulong, P, I, I, I, I, I]

    def decode(file, screen):
        data, handle = open(file, "rb").read(), lib.tjInitDecompress()
        w, h, s, c = I(), I(), I(), I()
        lib.tjDecompressHeader3(handle, data, len(data), *map(ctypes.byref, (w, h, s, c)))
        w, h = (w.value, h.value) if not screen else ((w.value + 1) // 2, (h.value + 1) // 2)
        out = fresh(w * h * 3)
        assert lib.tjDecompress2(handle, data, len(data), out, w, w * 3, h, 0, 0) == 0, "tjDecompress2 failed"
        lib.tjDestroy(P(handle))
        return w, h, out, w * 3
    return decode


def libpng():
    lib = library("png16", "png")

    class Image(ctypes.Structure):      # png_image of png.h
        _fields_ = [("opaque", ctypes.c_void_p)] + [(n, ctypes.c_uint32) for n in ("version", "width", "height", "format", "flags", "entries", "warned")] + [
            ("message", ctypes.c_char * 64)]
    lib.png_image_finish_read.argtypes = [ctypes.c_void_p, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_int32, ctypes.c_void_p]

    def decode(file, screen):
        im = Image(version=1)
        assert lib.png_image_begin_read_from_file(ctypes.byref(im), os.fsencode(file)), im.message
        im.format, out = 2, fresh(im.width * im.height * 3)     # 2: PNG_FORMAT_RGB
        assert lib.png_image_finish_read(ctypes.byref(im), None, out, im.width * 3, None), im.message
        return im.width, im.height, out, im.width * 3
    return decode


def libwebp():
    lib, P, S = library("webp"), ctypes.c_void_p, ctypes.c_size_t
    lib.WebPGetInfo.argtypes = [ctypes.c_char_p, S, P, P]
    lib.WebPDecodeRGBInto.argtypes, lib.WebPDecodeRGBInto.restype = [ctypes.c_char_p, S, P, S, ctypes.c_int], P

    def decode(file, screen):
        data, w, h = open(file, "rb").read(), ctypes.c_int(), ctypes.c_int()
        assert lib.WebPGetInfo(data, len(data), ctypes.byref(w), ctypes.byref(h)), "not a WebP"
        w, h = w.value, h.value
        out = fresh(w * h * 3)
        assert lib.WebPDecodeRGBInto(data, len(data), out, w * h * 3, w * 3), "WebPDecodeRGBInto failed"
        return w, h, out, w * 3
    return decode


def libvips():
    lib, P = library("vips"), ctypes.c_void_p
    assert lib.vips_init(b"speed") == 0
    lib.vips_cache_set_max(0)       # (It keeps what it has done: a WebP took 2 ms the second time.)
    # (What comes after the arguments named here is variadic, and ends with NULL.)
    lib.vips_image_new_from_file.argtypes, lib.vips_image_new_from_file.restype = [ctypes.c_char_p], P
    lib.vips_thumbnail.argtypes = [ctypes.c_char_p, P, ctypes.c_int]
    lib.vips_image_write_to_memory.argtypes, lib.vips_image_write_to_memory.restype = [P, P], P
    lib.vips_error_buffer.restype, lib.g_free.argtypes, lib.g_free.restype = ctypes.c_char_p, [P], None
    for f in (lib.vips_image_get_width, lib.vips_image_get_height, lib.g_object_unref):
        f.argtypes = [P]

    def decode(file, screen):
        im, size = P(), ctypes.c_size_t()
        if screen:
            lib.vips_thumbnail(os.fsencode(file), ctypes.byref(im), SCREEN, None)
        else:
            im.value = lib.vips_image_new_from_file(os.fsencode(file) + b"[access=sequential]", None)
        out = im.value and lib.vips_image_write_to_memory(im, ctypes.byref(size))
        assert out, lib.vips_error_buffer()
        w, h = lib.vips_image_get_width(im), lib.vips_image_get_height(im)
        pixels = (ctypes.c_ubyte * size.value).from_address(out)
        weakref.finalize(pixels, lib.g_free, out)
        lib.g_object_unref(im)
        return w, h, pixels, size.value // h
    return decode


def imageio():
    P, S, B = ctypes.c_void_p, ctypes.c_size_t, ctypes.c_char_p
    cf, cg, io = (ctypes.CDLL(f"/System/Library/Frameworks/{n}.framework/{n}") for n in ("CoreFoundation", "CoreGraphics", "ImageIO"))
    for lib, name, back, *args in (
            (cf, "CFDataCreate", P, P, B, ctypes.c_long), (cf, "CFDataGetBytePtr", P, P), (cf, "CFDataGetLength", ctypes.c_long, P),
            (cf, "CFNumberCreate", P, P, ctypes.c_long, P), (cf, "CFDictionaryCreate", P, P, P, P, ctypes.c_long, P, P), (cf, "CFRelease", None, P),
            (io, "CGImageSourceCreateWithData", P, P, P), (io, "CGImageSourceCreateImageAtIndex", P, P, S, P),
            (io, "CGImageSourceCreateThumbnailAtIndex", P, P, S, P), (cg, "CGImageGetWidth", S, P), (cg, "CGImageGetHeight", S, P),
            (cg, "CGImageGetBytesPerRow", S, P), (cg, "CGImageGetDataProvider", P, P), (cg, "CGDataProviderCopyData", P, P)):
        f = getattr(lib, name)
        f.restype, f.argtypes = back, args
    most = ctypes.c_int32(SCREEN)
    keys = (P * 2)(*(P.in_dll(io, "kCGImageSource" + n).value for n in ("CreateThumbnailFromImageAlways", "ThumbnailMaxPixelSize")))
    values = (P * 2)(P.in_dll(cf, "kCFBooleanTrue").value, cf.CFNumberCreate(None, 3, ctypes.byref(most)))      # 3: kCFNumberSInt32Type
    calls = [ctypes.addressof(ctypes.c_byte.in_dll(cf, f"kCFTypeDictionary{n}CallBacks")) for n in ("Key", "Value")]
    small = cf.CFDictionaryCreate(None, keys, values, 2, *calls)

    def decode(file, screen):
        data = open(file, "rb").read()
        data = cf.CFDataCreate(None, data, len(data))
        source = io.CGImageSourceCreateWithData(data, None)
        assert source, "not opened"
        im = io.CGImageSourceCreateThumbnailAtIndex(source, 0, small) if screen else io.CGImageSourceCreateImageAtIndex(source, 0, None)
        assert im, "no picture"
        pixels = cg.CGDataProviderCopyData(cg.CGImageGetDataProvider(im))       # (Here it is decoded, if it wasn't before.)
        assert pixels, "no pixels"
        w, h, row, n = cg.CGImageGetWidth(im), cg.CGImageGetHeight(im), cg.CGImageGetBytesPerRow(im), cf.CFDataGetLength(pixels)
        cf.CFRelease(source)
        cf.CFRelease(data)
        return w, h, (ctypes.c_ubyte * n).from_address(cf.CFDataGetBytePtr(pixels)), row
    return decode


LIBRARIES = {"libjpeg-turbo": turbojpeg, "libpng": libpng, "libwebp": libwebp, "libvips": libvips, "ImageIO": imageio}


def off(truth, got):
    """How far samples of a picture are from the one that was made (the mean of the differences), in whatever order its channels are."""
    n = got.shape[2]
    orders = [(0, 1, 2), (2, 1, 0)] + ([(1, 2, 3), (3, 2, 1)] if n == 4 else [])
    return min(float(abs(truth.astype(int) - got[:, :, list(o)].astype(int)).mean()) for o in orders)


def decode_main(name, how, truth, files):
    decode, total = LIBRARIES[name](), 0
    if len(files) == 1:
        decode(files[0], how == "screen")       # (not counted)
    for f in files:
        out = None          # (Giving the last one's memory back isn't counted.)
        t = time.perf_counter()
        w, h, out, row = decode(f, how == "screen")
        total += (time.perf_counter() - t) * 1000
    facts = {"ms": total, "size": [w, h]}
    if truth != "-":
        import numpy as np
        bpp, rows = min(4, row // w), np.lib.stride_tricks.as_strided(np.frombuffer(out, np.uint8), (h, row), (row, 1), writeable=False)
        facts["off"] = off(np.load(truth), rows[8::16, :w * bpp].reshape(-1, w, bpp)[:, 8::16])
    print(json.dumps(facts))


def build_wic(work):
    """Windows' own codecs, as wic.cs beside this calls them: (program, what is wrong with it). On Arm it has to be a program for Arm:
    one for any processor is started as x86-64 there, emulated, unless its manifest names arm64 (Windows 11 24H2)."""
    source, manifest = path(os.path.dirname(os.path.abspath(__file__)), "wic.cs"), path(work, "wic.manifest")
    with open(manifest, "w") as f:
        f.write('<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0"><application xmlns="urn:schemas-microsoft-com:asm.v3"><windowsSettings>'
                '<supportedArchitectures xmlns="http://schemas.microsoft.com/SMI/2024/WindowsSettings">amd64 arm64</supportedArchitectures>'
                '</windowsSettings></application></assembly>')
    folders = sorted(glob.glob(path(os.environ["WINDIR"], "Microsoft.NET", "Framework*64", "v4*")), key=lambda f: "Arm64" not in f)
    arm, emulated, said = platform.machine() == "ARM64" or any("Arm64" in f for f in folders), None, "no compiler of .NET here"
    for folder in folders:
        for kind in ["arm64", "anycpu"] if arm else ["anycpu"]:
            exe = path(work, f"wic-{'Arm64' if 'Arm64' in folder else 'x64'}-{kind}.exe")
            wrong = call([path(folder, "csc.exe"), "/nologo", "/optimize", "/platform:" + kind, "/win32manifest:" + manifest, "/lib:" + path(folder, "WPF"),
                          "/r:PresentationCore.dll", "/r:WindowsBase.dll", "/r:System.Xaml.dll", "/out:" + exe, source])[1]
            _, wrong, answer = (0, wrong, "") if wrong else call([exe, "decode", "whole", "-", path(work, "photo.png")])
            runs_as = (re.findall(r'"arch":"(\w+)"', answer) or ["?"])[0]
            print(f"TOOL Windows' codecs, called by {os.path.basename(exe)}:", " ".join(wrong.split())[-200:] if wrong else f"runs as {runs_as}")
            if not wrong and (runs_as == "ARM64" or not arm):
                return exe, None
            emulated, said = emulated or (None if wrong else exe), wrong
    if not emulated:
        print(f"LEFT OUT Windows' codecs: {said}")
    return emulated, "ran emulated" if emulated else None


# -- one program's part in a row ------------------------------------------------------------------------------------

class Part:
    """`who` in `row`, for its `columns`. `command` is run once a round; None: the program isn't here. Opening: `read` takes {column: ms} from
    what it said; converting: `out` is a file or folder it has to write. `doubt`: why its time isn't to be trusted."""
    def __init__(self, row, who, command, read=None, out=None, check=None, columns=("ms",), doubt=None):
        self.row, self.who, self.command, self.read, self.out, self.check = row, who, command, read, out, check
        self.columns, self.doubt, self.absent, self.times, self.result, self.failed = columns, doubt, command is None, {}, "", None

    def run(self, counted):
        if self.failed or self.absent:
            return
        if self.out:
            shutil.rmtree(self.out) if os.path.isdir(self.out) else os.path.exists(self.out) and os.remove(self.out)
            if self.check.many:
                os.makedirs(self.out)
        took, self.failed, said = call(self.command)
        got = {"ms": took}
        try:
            if not self.failed and self.read:
                got = self.read(said)
            if not self.failed and self.out:
                self.result = self.check(self.out, self.result if counted else None)
        except Exception as e:
            self.failed = f"{type(e).__name__}: {e}" if str(e) else repr(e)
        if self.failed:
            self.absent = bool(re.search(r"no \S+ library here", self.failed))
            print(f"{'FAILED' if self.who == 'DFV' else 'LEFT OUT'} {self.who} in '{self.row}': {' '.join(self.failed.split())[-300:]}", flush=True)
        for column in got if counted and not self.failed else ():
            self.times.setdefault(column, []).append(got[column])


class Result:
    """Whether a conversion's result is right: its kind, its size, its pixels; and what it is, in words. After round 0: that it is as large as then."""
    def __init__(self, work, kind, size, many=0):
        self.work, self.kind, self.size, self.many = work, kind, size, many

    def __call__(self, out, before):
        from PIL import Image, ImageChops, ImageStat, JpegImagePlugin
        files = sorted(glob.glob(path(out, "*"))) if self.many else [out]
        assert all(map(good, files)) and len(files) == (self.many or 1), f"{len(files)} files of {self.many or 1}, or an empty one"
        said = f"{sum(map(os.path.getsize, files)) / 1e6:.1f} MB"
        if before:
            assert before.startswith(said), f"{said}, and before it was {before}"
            return before
        for i, f in enumerate(files):
            with Image.open(f) as im:
                assert (im.format, im.size) == (self.kind, self.size), f"{im.format} {im.size}, not {self.kind} {self.size}"
                if i == 0:
                    if self.kind == "JPEG":
                        sampling = {0: "4:4:4", 1: "4:2:2", 2: "4:2:0"}.get(JpegImagePlugin.get_sampling(im), "?")
                        scale = sum(im.quantization[0]) / 3688 * 100        # (of the standard's table for brightness)
                        said += f" {sampling} q{round((200 - scale) / 2 if scale <= 100 else 5000 / scale)}"
                    with Image.open(path(self.work, "truth-many.png" if self.many else "truth.png")) as truth:
                        small = im.convert("RGB").resize(truth.size, Image.Resampling.BOX)
                        far = max(ImageStat.Stat(ImageChops.difference(small, truth)).mean)
                    assert far < 3, f"not the same picture: {far:.1f} off"
        return said


OPENED = "photo.jpg", "photo422.jpg", "progressive.jpg", "photo.png", "photo.webp", "photo.heic", "photo.avif", "photo.tif"
TO_JPEG = ("PNG", "photo.png"), ("HEIC", "photo.heic"), ("TIFF", "photo.tif")


def openings(a, work, size, lacks, wic, emulated, names=OPENED):
    """What opens the pictures. Columns: `whole` (all cores), `one` (one), `first` (the first there is to see)."""
    truth, many, me = path(work, "truth.npy"), path(work, "many"), [sys.executable, os.path.abspath(__file__), "decode"]

    def dfv(columns):
        def read(said):
            facts = json.loads(said.splitlines()[0])
            assert not facts["error"] and not facts["warning"], facts["error"] or facts["warning"]
            return {c: facts["median_first_band_ms" if c == "first" else "median_total_ms"] for c in columns}
        return read

    def theirs(columns, samples=None):
        def read(said):
            facts = json.loads(next(line for line in said.splitlines() if line.startswith("{")))
            if samples:
                import numpy as np
                facts["off"] = off(np.load(truth), np.fromfile(samples, np.uint8).reshape(np.load(truth).shape))
            assert "first" in columns and len(columns) == 1 or columns == ["next"] or facts["size"] == list(size), f"it is {facts['size']}"
            assert facts.get("off", 0) < 8, f"not the same picture: {facts['off']:.1f} off"
            return {c: facts["ms"] for c in columns}
        return read

    def dwebp(said):
        assert f"{size[0]} x {size[1]}" in said, said[-200:]
        return dict.fromkeys(("whole", "first"), float(re.search(r"Time to decode picture: ([\d.]+)s", said)[1]) * 1000)

    parts, small = [], sorted(glob.glob(path(many, "*.jpg")))

    def add(row, who, command, columns, read, doubt=None):
        parts.append(Part(row, who, command, read, columns=columns, doubt=doubt))
    for name in names:
        if name in lacks:
            print(f"LEFT OUT {name}: {lacks[name]}")
            continue
        file, kind = path(work, name), name.split(".")[1]
        alone = {"jpg": "libjpeg-turbo", "png": "libpng", "webp": "libwebp"}.get(kind)
        row, whole, first = "open " + name, ["whole", "first"], ["first"]
        add(row, "DFV", [a.bench, "--runs", "1", file], whole, dfv(whole))
        if alone:
            add(row, "DFV", [a.bench, "--runs", "1", "--threads", "1", file], ["one"], dfv(["one"]))
        for who in filter(None, (alone, "ImageIO" if MAC else None, "libvips")):
            columns = whole + (["one"] if who == alone else [])
            add(row, who, me + [who, "whole", truth, file], columns, theirs(columns))
            if who not in ("libpng", "libwebp"):
                add(row, who + (" at half size" if who == alone else " at screen size"), me + [who, "screen", "-", file], first, theirs(first))
        if kind == "webp":
            add(row, "dwebp -mt", ["dwebp", "-mt", "-v", file] if shutil.which("dwebp") else None, whole, dwebp)
        if WINDOWS:
            samples = path(work, "samples.bin")
            add(row, "Windows' codecs", wic and [wic, "decode", "whole", samples, file], whole, theirs(whole, samples), emulated)
            add(row, "Windows' codecs at screen size", wic and [wic, "decode", "screen", "-", file], first, theirs(first), emulated)

    def folder(said):
        facts = json.loads(said.splitlines()[-1])
        assert facts["failed"] == 0 and facts["files"] == len(small), facts
        return {"next": facts["sum_median_total_ms"]}
    row = f"next picture: the folder of {len(small)}"
    add(row, "DFV", [a.bench, "--warmup", "0", "--runs", "1", "--folder", many], ["next"], folder)
    for who in ("libjpeg-turbo", "libvips", *(["ImageIO"] if MAC else [])):
        add(row, who, [*me, who, "whole", "-", *small], ["next"], theirs(["next"]))
    if WINDOWS:
        add(row, "Windows' codecs", wic and [wic, "decode", "whole", "-", many], ["next"], theirs(["next"]), emulated)
    return parts


def conversions(a, work, size, small, many, lacks, wic, emulated, to_jpeg=TO_JPEG, rows=None, others=None):
    """(`rows`: those alone. `others`, for weak.py: from a job to more programs for it, as (name, program, what makes the command, Part's `read`).)
    The jobs, and how each program is asked for the same: JPEG quality 90 (the folder 80) with 4:2:0; WebP libwebp's quality 92 and method 2,
    which is DFV's 90; PNG with zlib's level 7 and the filters tried, where a program has such settings."""
    w, h = size[0] // 2, size[1] // 2
    im = "magick" if shutil.which("magick") else "convert" if shutil.which("convert") and not WINDOWS else None
    im_name = "ImageMagick " + (re.search(r"ImageMagick (\d+)", call([im, "-version"])[2]) or [0, "?"])[1] if im else "ImageMagick"
    jpeg, vjpeg = ["-quality", "90", "-sampling-factor", "4:2:0"], "[Q=90,subsample-mode=on]"
    jobs = [  # row, from, to, DFV's, ImageMagick's, vips', sips'
        ("JPEG to PNG", "photo.jpg", "png", [], ["-quality", "75"], "[compression=7,filter=all]", []),
        ("JPEG to WebP", "photo.jpg", "webp", ["--quality", "90"], ["-quality", "92", "-define", "webp:method=2", "-define", "webp:thread-level=1"], "[Q=92,effort=2]", None),
        *((f"{n} to JPEG", f, "jpg", ["--quality", "90", "--subsampling", "420"], jpeg, vjpeg, ["-s", "formatOptions", "90"])
          for n, f in to_jpeg),
        ("JPEG to JPEG at half size", "photo.jpg", "jpg", ["--quality", "90", "--subsampling", "420", "--size", f"{w}x{h}"],
         ["-resize", f"{w}x{h}!", *jpeg], vjpeg, ["-s", "formatOptions", "90", "--resampleWidth", str(w)]),
        ("WebP to PNG", "photo.webp", "png", [], ["-quality", "75"], "[compression=7,filter=all]", []),
    ]
    parts, kinds = [], {"jpg": "JPEG", "png": "PNG", "webp": "WEBP"}
    for row, source, to, dfv, magick, vips, sips in jobs:
        if rows and row not in rows:
            continue
        if source in lacks:
            print(f"LEFT OUT '{row}': no {source}")
            continue
        file, half, check = path(work, source), "half" in row, Result(work, kinds[to], (w, h) if "half" in row else size)
        n = len(parts)

        def add(who, program, make_command, read=None):
            out = path(work, f"out{n}-{re.sub('[^a-zA-Z]', '', who)}.{to}")
            there = program and shutil.which(program)
            parts.append(Part(row, who, make_command(out) if there else None, read, out, check, doubt=emulated if program == wic else None))
        add("DFV", a.app, lambda out: [a.app, "convert", file, out, *dfv])
        # (ImageMagick is told that half is enough, so that its JPEG reader may give less.)
        add(im_name, im, lambda out: [im, *(["-define", f"jpeg:size={w}x{h}"] if half else []), file, *magick, out])
        add("vips", "vips", lambda out: ["vips", "thumbnail", file, out + vips, str(w)] if half else ["vips", "copy", file, out + vips])
        if MAC and sips is not None:
            add("sips", "sips", lambda out: ["sips", "-s", "format", {"jpg": "jpeg"}.get(to, to), *sips, file, "--out", out])
        if to == "webp":
            add("cwebp", "cwebp", lambda out: ["cwebp", "-quiet", "-mt", "-q", "92", "-m", "2", file, "-o", out])
        if source == "photo.webp":
            add("dwebp", "dwebp", lambda out: ["dwebp", "-quiet", "-mt", file, "-o", out])
        if source == "photo.heic" and not WINDOWS:
            add("heif-convert", "heif-convert", lambda out: ["heif-convert", "-q", "90", file, out])
        if WINDOWS and to != "webp":
            add("Windows' codecs", wic, lambda out: [wic, "convert", file, out, "90", str(w if half else 0)])
        for other in others(file, to, (w, h) if half else None) if others else ():
            add(*other)
    row, folder, check = f"folder of {many} JPEGs to JPEG", path(work, "many"), Result(work, "JPEG", small, many)
    files, one = sorted(glob.glob(path(folder, "*.jpg"))), ["-quality", "80", "-sampling-factor", "4:2:0"]
    mogrify = ["magick", "mogrify"] if im == "magick" else ["mogrify"]
    each = f"cd '{folder}' && ls *.jpg | xargs -P {CORES} "     # (a program for each core, with an even share of the files or one after the other)
    share = f"-n {-(-many // CORES)} sh -c "
    ways = [("DFV", a.app, lambda out: [a.app, "convert", folder, "--to", "jpeg", "--out", out, "--quality", "80", "--subsampling", "420"]),
            (im_name + " (one process)", im, lambda out: [*mogrify, "-path", out, *one, *files])]
    if WINDOWS:
        ways += [("Windows' codecs", wic, lambda out: [wic, "folder", folder, out, "80"])]
    else:
        ways += [(im_name + " (one for each core)", im, lambda out: ["sh", "-c", f"""{each}{share}'{" ".join(mogrify)} -limit thread 1 -path "{out}" {" ".join(one)} "$@"' sh"""]),
                 ("vips (one for each core)", "vips", lambda out: ["sh", "-c", f"{each}-I@ vips copy @ '../{os.path.basename(out)}/@[Q=80,subsample-mode=on]'"])]
    if MAC:
        ways += [("sips", "sips", lambda out: ["sips", "-s", "format", "jpeg", "-s", "formatOptions", "80", *files, "--out", out]),
                 ("sips (one for each core)", "sips", lambda out: ["sh", "-c", f"""{each}{share}'sips -s format jpeg -s formatOptions 80 "$@" --out "{out}"' sh"""])]
    if rows and row not in rows:
        return parts
    for who, program, command, *_ in ways + (others(folder, "jpg", None) if others else []):
        out = path(work, "many-" + re.sub("[^a-zA-Z]", "", who))
        parts.append(Part(row, who, command(out) if program and shutil.which(program) else None, out=out, check=check, doubt=emulated if program == wic else None))
    return parts


# -- what it comes to -----------------------------------------------------------------------------------------------

def verdict(kind, dfv, other, blocks=()):
    """1.2 for one job on a runner (`kind`: open, convert, or see for what only a window can show). "met here" is met once a second job says so too, and takes 7
    rounds of both, and nothing in `blocks`: others that might have been faster, had all gone well."""
    if not dfv or not other:
        return "open"
    ratio = statistics.median(other) / statistics.median(dfv)
    if kind == "see":
        return "open"           # (the screen decides, and there is none: what is timed is told)
    if ratio >= AHEAD and (kind != "convert" or max(dfv) < statistics.median(other)):
        rounds = min(len(dfv), len(other))
        return "undecided" if blocks else "met here" if rounds >= 7 else f"ahead in {rounds} rounds"
    return "behind" if ratio < (1.05 if kind == "convert" else 0.87) else "undecided"


COLUMNS = dict(whole="whole picture, all cores", one="whole picture, one core", first="first rows, against their first picture", next="decoding alone", ms="start to exit")


def missing(parts):
    """Of a row's others: what forbids to call it met, and who just isn't here."""
    blocks, absent = [], []
    for p in parts:
        if p.absent:
            (blocks if p.who in OWN else absent).append(f"no {p.who} here")
        elif p.failed or p.doubt:
            blocks.append(f"{p.who} {'failed' if p.failed else p.doubt}")
    return blocks, absent


def table(name, parts):
    rows, order = [], list(dict.fromkeys((p.row, c) for p in parts for c in COLUMNS if c in p.columns))
    for row, column in order:
        here = [p for p in parts if p.row == row and column in p.columns]
        them, broken = {p.who: p for p in here if p.times.get(column) and not p.failed}, [p for p in here if p.who == "DFV" and p.failed]
        if not them and not broken:
            continue
        kind, mine = "convert" if column == "ms" else "open" if column in ("whole", "one") else "see", them.pop("DFV", None)
        mine = mine and mine.times[column]
        others = sorted(them.values(), key=lambda p: statistics.median(p.times[column]))
        best, (blocks, absent) = others[0] if others else None, missing([p for p in here if p.who != "DFV"])
        rows.append(dict(system=name, row=f"{row}: {COLUMNS[column]}", kind=kind, dfv=mine, best=best and best.who,
                         ratio=round(statistics.median(best.times[column]) / statistics.median(mine), 2) if best and mine else None,
                         verdict="DFV FAILED" if broken else verdict(kind, mine, best and best.times[column], blocks), without=blocks + absent,
                         others={p.who: p.times[column] for p in others}, results={p.who: p.result for p in here if p.result}))
    return rows


def doubts(parts):
    """A library that takes longer to open a file than its own program takes to open and save it was called in a bad way here: its row proves nothing."""
    for p in parts:
        tool = {"ImageIO": "sips", "libvips": "vips"}.get(p.who, p.who)
        for q in parts:
            if p.times.get("whole") and q.who == tool and q.times.get("ms") and p.command[-1] in q.command and statistics.median(p.times["whole"]) > statistics.median(q.times["ms"]):
                p.doubt = p.doubt or "timed badly"
                print(f"DOUBT '{p.row}': {p.who} {ms(p.times['whole'])}, but '{q.row}' takes {q.who} {ms(q.times['ms'])} in all")


def why(verdict, without):
    return verdict + (f" ({'; '.join(without)})" if without else "")


def ms(times):
    return f"{statistics.median(times):.1f} ms ({min(times):.1f}-{max(times):.1f})" if times else "-"


def tell(rows, title):
    lines = []
    for r in rows:
        others = "; ".join(f"{who} {ms(t)}{', ' + r['results'][who] if who in r['results'] else ''}" for who, t in r["others"].items()) or "nobody"
        mine = ms(r["dfv"]) + (", " + r["results"]["DFV"] if "DFV" in r["results"] else "")
        lines.append((r["row"], "DFV " + mine, others, f"{r['ratio']}x" if r["ratio"] else "-", why(r["verdict"], r["without"])))
        print(f"ROW {r['system']}", *lines[-1], sep=" | ")
    summary(title, ("row", "DFV", "the others, the fastest first", "ratio", "verdict"), lines)


def summary(title, head, lines):
    if os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as f:
            f.write("\n".join([f"### {title}", "", *("| " + " | ".join(r) + " |" for r in (head, ["---"] * len(head), *lines)), "", ""]))


def join(files):
    rows, lines = {}, []
    for f in sorted(files):
        for r in json.load(open(f, encoding="utf-8"))["rows"]:
            rows.setdefault((r["system"], r["row"]), []).append(r)
    for (system, row), runs in rows.items():
        said = sorted({r["verdict"] for r in runs})
        both = said[0] if len(said) == 1 or "DFV FAILED" in said else "undecided"
        both = {"met here": "met" if len(runs) > 1 else "met in one job alone"}.get(both, both)
        lines.append((system, row, " and ".join(f"{r['ratio']}x ({r['best']})" if r["ratio"] else "-" for r in runs), why(both, dict.fromkeys(w for r in runs for w in r["without"]))))
        print("ROW " + " | ".join(lines[-1]))
    summary("Both jobs together", ("system", "row", "the fastest other's time / DFV's", "verdict"), lines)


def stages(a, work):
    """Where DFV's time goes, in medians of 5 (JPEG, HEIC and WebP; a conversion to JPEG from its start to its exit, and
    its clock from the program's start on), and a JPEG's stages each alone; and on a Mac where macOS' goes with a HEIC, for a few ways of asking it."""
    found, jpeg = [], ("open", "first_band", "decode", "total", "check")
    for threads in ([], ["--threads", "1"]):
        for name, more, wanted in (("photo.jpg", [], jpeg), ("photo422.jpg", [], jpeg), ("photo.heic", [], jpeg), ("photo.webp", ["--webp-stages"], ("stage_one", "stage_two_one_thread", "decode"))):
            if not os.path.exists(path(work, name)):
                continue
            _, wrong, said = call([a.bench, "--runs", "5", *threads, *more, path(work, name)])
            facts = {} if wrong else json.loads(said.splitlines()[0])
            took = {w: facts.get(f"median_{w}_ms", facts.get(f"{w}_ms")) for w in wanted}
            found.append(dict(file=name, threads=facts.get("threads"), ms=took))
            by = f", {facts['how']}" if name.endswith(".heic") and "how" in facts else ""      # (Who decoded it. On a Mac "HEIC via ImageIO" is the slow way.)
            print(f"STAGES {a.name} | {name} | {facts.get('threads')} threads{by} | " + (wrong or ", ".join(f"{k} {v} ms" for k, v in took.items())))
    # What a JPEG costs on one thread, stage by stage: for the Arm machines, which are only here (seconds).
    if os.path.exists(path(work, "photo.jpg")):
        _, wrong, said = call([a.bench, "--jpeg-stages", "--runs", "5", path(work, "photo.jpg")])
        took = {} if wrong else {k[:-3]: v for k, v in json.loads(said.splitlines()[0]).items() if k.endswith("_ms")}
        found.append(dict(file="photo.jpg", threads=1, one_by_one=took))
        print(f"STAGES {a.name} | photo.jpg, each alone | 1 threads | " + (wrong or ", ".join(f"{k} {v} ms" for k, v in took.items())))
    for name in ("photo.heic", "photo.jpg", "photo.avif"):
        source, runs = path(work, name), []
        if not os.path.exists(source):
            continue
        for _ in range(5):
            took, wrong, said = call([a.app, "convert", source, path(work, "stages.jpg"), "--trace"])
            if wrong:
                break
            facts = json.loads(next(line for line in reversed(said.splitlines()) if line.startswith("{")))
            runs.append({"start_to_exit_ms": took, **{k: v for k, v in facts.items() if k.endswith("_ms") and isinstance(v, (int, float))}})
        # (The first picture of a process: what the decoder's own start costs beside a second.)
        cold = {} if wrong else json.loads(call([a.bench, "--runs", "2", "--warmup", "0", source])[2].splitlines()[0])
        took = {} if wrong else {k[:-3]: round(statistics.median(r.get(k, 0) for r in runs), 1) for k in runs[0]}
        found.append(dict(file=name, to="jpeg", ms=took, first_and_second=cold.get("decode_ms")))
        print(f"STAGES {a.name} | {name} to JPEG | " + (wrong or ", ".join(f"{k} {v} ms" for k, v in took.items()) + f"; decoded first and again in one process {cold.get('decode_ms')} ms"))
    heic = path(work, "photo.heic")
    if platform.system() == "Darwin" and os.path.exists(heic):
        _, wrong, said = call([sys.executable, path(os.path.dirname(os.path.abspath(__file__)), "heic_ways.py"), heic])
        for way in [] if wrong else map(json.loads, said.splitlines()):
            found.append(dict(file="photo.heic", way=way))
            print(f"STAGES {a.name} | photo.heic by {way.pop('way')} | " + (way.pop("wrong") or ", ".join(f"{k} {v}" for k, v in way.items() if v is not None)))
        if wrong:
            print(f"LEFT OUT the ways to a HEIC: {wrong}")
    return found


def main():
    if sys.argv[1:2] == ["decode"]:
        return decode_main(*sys.argv[2:5], sys.argv[5:])
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="what", required=True)
    run = sub.add_parser("run")
    for flag in ("--app", "--bench", "--out"):
        run.add_argument(flag, required=True)
    for flag, default in (("--name", platform.system()), ("--libs", ""), ("--work", "speed-work"), ("--size", "6000x4000"), ("--rounds", 7), ("--many", 100), ("--minutes", 25)):
        run.add_argument(flag, default=default, type=type(default))
    sub.add_parser("join").add_argument("files", nargs="+")
    a = ap.parse_args()
    begun = time.monotonic()
    if a.what == "join":
        return join(a.files)
    a.app, a.bench, work = os.path.abspath(a.app), os.path.abspath(a.bench), os.path.abspath(a.work)
    os.environ["DFV_SPEED_LIBS"] = a.libs and os.path.abspath(a.libs)
    os.makedirs(work)       # (A new one: nothing of an earlier run is measured.)
    size = tuple(map(int, a.size.split("x")))
    lacks, small = make(work, *size, a.many)
    made = {f: os.path.getsize(path(work, f)) for f in sorted(os.listdir(work)) if f.startswith(("photo", "progressive"))}
    made["many"] = sum(os.path.getsize(f) for f in glob.glob(path(work, "many", "*")))
    print(f"{a.name}: {platform.platform()}, {platform.machine()}, {CORES} cores; {size[0]}x{size[1]}, " + ", ".join(f"{f} {n / 1e6:.1f} MB" for f, n in made.items()))
    tools = {}
    for tool, *ask in (("magick", "-version"), ("convert", "-version"), ("vips", "--version"), ("cwebp", "-version"), ("dwebp", "-version"), ("heif-convert", "--version"), ("sips", "--version")):
        if shutil.which(tool) and not (WINDOWS and tool == "convert"):
            tools[tool] = (call([tool, *ask])[2].splitlines() or ["?"])[0]
        print(f"TOOL {tool}: {tools[tool]}" if tool in tools else f"LEFT OUT {tool}: not on this machine", flush=True)
    import numpy as np
    wic, wrong, truth = build_wic(work) if WINDOWS else (None, None), [], np.load(path(work, "truth.npy"))
    # DFV's own pixels, once: engine_bench says only how long it took.
    for f in made:
        if f != "many":
            _, bad, said = call([a.bench, "--warmup", "0", "--runs", "1", "--dump", path(work, "dump.raw"), path(work, f)])
            far = 99 if bad or not good(path(work, "dump.raw")) else off(truth, np.fromfile(path(work, "dump.raw"), np.uint8).reshape(size[1], size[0], 3)[8::16, 8::16])
            if far > 8:
                wrong.append(f"DFV opens {f} wrongly ({far:.1f} off): {said[-300:]}")
    parts = openings(a, work, size, lacks, *wic) + conversions(a, work, size, small, a.many, lacks, *wic)
    rounds = 0
    for i in range(a.rounds + 1):
        if i > 3 and time.monotonic() - begun > a.minutes * 60:
            break
        # (Row by row, so that a row's programs run right after each other.)
        for row in dict.fromkeys(p.row for p in parts):
            for p in [p for p in parts if p.row == row][::-1 if i % 2 else 1]:
                p.run(i > 0)
        rounds = i
        print(f"round {i} of {a.rounds} done after {(time.monotonic() - begun) / 60:.1f} minutes", flush=True)
    found = stages(a, work)
    doubts(parts)
    rows = table(a.name, parts)
    tell(rows, f"{a.name}: {platform.machine()}, {CORES} cores, {rounds} rounds of {a.rounds}")
    wrong += [f"DFV in '{p.row}': {p.failed}" for p in parts if p.who == "DFV" and p.failed]
    json.dump(dict(name=a.name, platform=platform.platform(), cores=CORES, rounds=rounds, size=size, files=made, tools=tools, rows=rows,
                   stages=found, left_out=[f"{p.who} in '{p.row}': {p.failed}" for p in parts if p.failed], lacks=lacks, wrong=wrong), open(a.out, "w", encoding="utf-8"), indent=1)
    print(*wrong, f"{(time.monotonic() - begun) / 60:.1f} minutes in all", sep="\n")
    return bool(wrong)


if __name__ == "__main__":
    sys.exit(main())
