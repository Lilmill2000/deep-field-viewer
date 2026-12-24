"""Write the export tests' fixtures: what the Python engine says (PHASE2_DESIGN.md §8.4).

Run with the repository's own environment:

    .venv\\Scripts\\python.exe native\\dfv_engine\\tests\\fixtures\\make_export.py [--out DIR]

The files go into native/target/fixtures/export/ (or DIR):

  check_size.json   imaging.check_size for every SAVE key over a grid of sizes,
                    lossless None/True/False: the ValueError text or null
  memory.json       imaging.check_memory and imaging._memory_error for every key,
                    with available_ram patched (10 MB, 5.5 MB, 128 KB, 64 GB)
  colour_plan.json  imaging.colour_plan for profiles (profiles/*.icc, None, empty,
                    junk) x colour auto/srgb x every key x grey x lossless
  geometry.json     is_level, box_extent, axis_crop_pixels, _turn_area (or its
                    refusal), _turn_shrink, _turn_shrinks, _turn_copy_bytes, and
                    the dfv_core calls _native_resized and _native_turned make
                    (recorded by standing in for native.resize / native.affine),
                    for 500 seeded cases and those of tests/test_save_geometry.py
  settings.json     the SaveFormat table, EXT_TO_KEY, STREAMED, BANDED, saver,
                    the encoder constants, native_quality and every *_settings
                    for q = 0..101, tiff_strip_rows for widths 1..70000,
                    tifffile.rational for 2,000 seeded ppi values and the probe's,
                    jpeg_parallel._exif_resolution bytes
  dqt.json          the two DQT payloads of imagecodecs.jpeg8_encode, q = 1..100
  jpeg/             pictures (.raw RGB) and jpeg_parallel.encode(..., optimize=True)
                    of them (.jpg), with the arguments in index.json: sizes from 1 x 1
                    up, qualities 1-100, 4:4:4 / 4:2:2 / 4:2:0, profiles of one and
                    two APP2 chunks, ppi 72.4 to 25,400,000 and none, sampled tables
  lzw/              input strips and imagecodecs.lzw_encode outputs (index.json), and
                    a pack of short streams (edges.json, edges.in, edges.lzw)
  tiff/             pictures (.raw RGB, .icc) and formats.save_array's tifffile.imwrite
                    of them without the Software tag (.tif), arguments in index.json:
                    classic and BigTIFF, one strip and several, SHORT / LONG counts,
                    profiles inline and not, none
  target.json       imaging._check_target and _replace in a scratch folder (written
                    <dir>): a folder, a missing folder, read-only, held open,
                    the file being read, a .part that is a folder, a stale .part, a hidden .part,
                    a long name; and ntpath.split of a list of paths
  srgb.icc          imaging.srgb_profile_bytes(), with its sha256 in index.json

Everything comes from fixed seeds, so two runs give identical files. It
refuses to run while a benchmark is running (PHASE1_DESIGN.md §0.1).
--srgb-source also writes srgb.icc into native/dfv_engine/src/export/ (the
committed copy the engine embeds).
"""
import argparse
import hashlib
import json
import math
import os
import shutil
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.abspath(os.path.join(HERE, "..", "..", "..", ".."))
DEFAULT_OUT = os.path.join(REPO, "native", "target", "fixtures", "export")
SOURCE_ICC = os.path.join(REPO, "native", "dfv_engine", "src", "export", "srgb.icc")

# The benchmark check of PHASE1_DESIGN.md §0.1, word for word (as make.py).
BENCH_QUERY = ("Get-CimInstance Win32_Process -Filter \"Name='python.exe' or Name='pythonw.exe'\" | "
               "Where-Object CommandLine -match 'open_bench|export_bench|jobrun|analyse' | "
               "ForEach-Object { \"$($_.ProcessId)`t$($_.CommandLine)\" }")
REFUSED = 3     # exit code when a benchmark is running
MB = 1024 * 1024


def benchmark_processes():
    """(pid, command line) of every benchmark process running now, this one excepted."""
    out = subprocess.run(["powershell", "-NoProfile", "-NonInteractive", "-Command", BENCH_QUERY],
                         capture_output=True, text=True, timeout=120)
    if out.returncode != 0:
        raise SystemExit(f"make_export.py: the benchmark check failed: {out.stderr.strip()}")
    mine = {os.getpid(), os.getppid()}
    found = []
    for line in out.stdout.splitlines():
        pid, _, command = line.strip().partition("\t")
        if pid.isdigit() and int(pid) not in mine:
            found.append((int(pid), command))
    return found


def sha(data):
    return hashlib.sha256(data).hexdigest()


def dump(path, value):
    with open(path, "w", encoding="utf-8", newline="\n") as fh:
        json.dump(value, fh, indent=1, sort_keys=True, ensure_ascii=False)
        fh.write("\n")


def text_of(work):
    """The ValueError text `work` raises, or None."""
    try:
        work()
    except ValueError as exc:
        return str(exc)
    return None


# --------------------------------------------------------------------------------------
# check_size, memory
# --------------------------------------------------------------------------------------

SIDES = (1, 2, 999, 1000, 12247, 12248, 12500, 16383, 16384, 16385, 19999, 20000, 32767, 32768,
         65500, 65501, 65535, 65536, 70000, 1_000_000)


def make_check_size(im, formats):
    cases = []
    for key in formats.SAVE:
        fmt = formats.SAVE[key]
        for w in SIDES:
            for h in SIDES:
                for lossless in (None, False, True):
                    cases.append({"key": key, "w": w, "h": h, "lossless": lossless,
                                  "text": text_of(lambda: im.check_size(fmt, w, h, lossless))})
    # Around the pixel limits: QOI's 399,999,999 and WebP's lossy 150,000,000.
    for key, w, h in (("qoi", 19999, 20000), ("qoi", 20000, 20000), ("qoi", 399_999_999, 1),
                      ("qoi", 400_000_000, 1), ("webp", 12247, 12248), ("webp", 12000, 12500),
                      ("webp", 12001, 12500), ("webp", 10000, 15000), ("webp", 10001, 15000),
                      ("webp", 16383, 9155), ("webp", 16383, 9156), ("webp", 16383, 16383)):
        for lossless in (None, False, True):
            cases.append({"key": key, "w": w, "h": h, "lossless": lossless,
                          "text": text_of(lambda: im.check_size(formats.SAVE[key], w, h, lossless))})
    return cases


def make_memory(im, formats):
    real = im.available_ram
    rams = (10 * MB, 5 * MB + MB // 2, MB // 8, 64 << 30, 0)
    sizes = ((600, 400), (600, 450), (1000, 1000), (4000, 3000), (20000, 20000), (65501, 2), (2, 70000),
             (100_000, 100_000), (16384, 16384))
    check, errors = [], []
    try:
        for ram in rams:
            im.available_ram = lambda: ram
            for key in formats.SAVE:
                fmt = formats.SAVE[key]
                for w, h in sizes:
                    for lossless in (False, True):
                        for built in (False, True):
                            check.append({"ram": ram, "key": key, "w": w, "h": h, "lossless": lossless,
                                          "built": built,
                                          "text": text_of(lambda: im.check_memory(fmt, w, h, lossless, built))})
                        for need in (1, 700_000, 7_920_000, 1 << 30, 3 * (1 << 30) + 12345, 10**12):
                            errors.append({"ram": ram, "key": key, "w": w, "h": h, "lossless": lossless,
                                           "need": need,
                                           "text": str(im._memory_error(fmt, w, h, lossless, need))})
    finally:
        im.available_ram = real
    return {"check_memory": check, "memory_error": errors}


# --------------------------------------------------------------------------------------
# colour_plan
# --------------------------------------------------------------------------------------

def make_colour_plan(out, im, formats):
    import pyvips
    sys.path.insert(1, os.path.join(REPO, "tests"))
    from _util import rgb_profile, grey_profile, table_profile
    folder = os.path.join(out, "profiles")
    os.makedirs(folder)
    black = pyvips.Image.black(2, 2, bands=3).copy(interpretation="srgb")
    profiles = {
        "vips_p3": bytes(black.icc_transform("p3").get("icc-profile-data")),
        "vips_srgb": bytes(black.icc_transform("srgb").get("icc-profile-data")),
        "adobe": rgb_profile("Adobe RGB (1998)", "adobe", 2.2),
        "p3_g22": rgb_profile("Display P3 (gamma 2.2)", "p3", 2.2),
        "prophoto": rgb_profile("ProPhoto RGB", "prophoto", 1.8),
        "srgb_linear": rgb_profile("sRGB Linear (g10)", "srgb", 1.0),
        "srgb_g22": rgb_profile("my own space", "srgb", 2.2),
        "srgb_matrix_g24": rgb_profile("sRGB IEC61966-2.1 (2.4 curve)", "srgb", 2.4),
        "adobe_named_other": rgb_profile("Camera space", "adobe", 2.2),
        "grey_g22": grey_profile("Gray Gamma 2.2", 2.2),
        "grey_linear": grey_profile("Linear Gray", 1.0),
        "lcms_srgb": im.srgb_profile_bytes(),
        "unnamed": rgb_profile("", "adobe", 2.2),
        "junk": b"this is not a colour profile at all" * 8,
        "cut": rgb_profile("Adobe RGB (1998)", "adobe", 2.2)[:100],
    }
    profiles["table_adobe"] = table_profile("Adobe RGB as a table", profiles["adobe"])
    colour_dir = os.path.join(os.environ.get("SystemRoot", r"C:\Windows"), "System32", "spool", "drivers", "color")
    for key, file in (("windows_srgb", "sRGB Color Space Profile.icm"), ("windows_swop", "RSWOP.icm")):
        try:
            with open(os.path.join(colour_dir, file), "rb") as fh:
                profiles[key] = fh.read()
        except OSError:
            pass
    srgb = im.srgb_profile_bytes()
    cases = []
    sources = [(None, None), ("", b"")] + sorted(profiles.items())
    for key, icc in sources:
        if icc:
            with open(os.path.join(folder, key + ".icc"), "wb") as fh:
                fh.write(icc)
        for colour in ("auto", "srgb"):
            for fkey in formats.SAVE:
                fmt = formats.SAVE[fkey]
                for grey in (False, True):
                    for lossless in (False, True):
                        convert, embed, note = im.colour_plan(icc, colour, fmt, grey, lossless)
                        if embed is None:
                            which = None
                        elif icc is not None and embed is icc:
                            which = "source"
                        elif embed == srgb:
                            which = "srgb"
                        else:
                            raise AssertionError(f"colour_plan embedded something else for {key}")
                        cases.append({"profile": key, "colour": colour, "key": fkey, "grey": grey,
                                      "lossless": lossless, "convert": bool(convert), "embed": which,
                                      "note": note})
    return {"profiles": sorted(k for k, v in profiles.items() if v), "cases": cases}


# --------------------------------------------------------------------------------------
# geometry
# --------------------------------------------------------------------------------------

def make_geometry(np, im, native):
    calls = []

    def resize(view, w, h, linear=False, threads=None, cancel=None, on_progress=None, box=None):
        calls.append({"op": "resize", "src": [int(view.shape[1]), int(view.shape[0])], "w": int(w), "h": int(h),
                      "linear": bool(linear), "box": None if box is None else [float(v) for v in box]})
        return np.broadcast_to(np.zeros(3, np.uint8), (h, w, 3))

    def affine(src, w, h, matrix, threads=None, cancel=None, on_progress=None, black_outside=True):
        calls.append({"op": "affine", "src": [int(src.shape[1]), int(src.shape[0])], "w": int(w), "h": int(h),
                      "matrix": [float(v) for v in matrix], "black_outside": bool(black_outside)})
        return np.broadcast_to(np.zeros(3, np.uint8), (h, w, 3))

    def picture(sw, sh):
        return np.broadcast_to(np.zeros(3, np.uint8), (sh, sw, 3))

    real = native.resize, native.affine
    native.resize, native.affine = resize, affine
    try:
        rng = np.random.default_rng(2505)
        boxes = []
        for i in range(500):
            sw = int(rng.integers(1, 20001)) if i % 5 else int(rng.integers(1, 300))
            sh = int(rng.integers(1, 20001)) if i % 7 else int(rng.integers(1, 300))
            w = float(rng.uniform(0.5, sw * 1.1))
            h = float(rng.uniform(0.5, sh * 1.1))
            if i % 3 == 0:
                w, h = float(round(w)), float(round(h))
            cx = float(rng.uniform(-0.2 * sw, 1.2 * sw)) if i % 11 == 0 else float(rng.uniform(w / 2, max(w / 2, sw - w / 2)))
            cy = float(rng.uniform(-0.2 * sh, 1.2 * sh)) if i % 11 == 0 else float(rng.uniform(h / 2, max(h / 2, sh - h / 2)))
            if i % 13 == 0:
                cx, cy = cx + 3 * sw, cy - 3 * sh     # far off the picture
            angle = [0.0, 1e-7, -1e-6, 1e-6, 90.0, -90.0, 180.0][i % 7] if i % 4 == 0 else float(rng.uniform(-180, 180))
            scale = float(np.exp(rng.uniform(math.log(0.03), math.log(4.0))))
            if i % 9 == 0:
                scale = 1.0
            out_w = max(1, round(w * scale))
            out_h = max(1, round(h * scale))
            if i % 17 == 0:
                out_w = max(1, round(w) - 1)
            boxes.append((sw, sh, (cx, cy, w, h), angle, out_w, out_h, bool(i % 2)))
        # tests/test_save_geometry.py
        W, H = 600, 400
        for size in [(round(200 * s), round(140 * s)) for s in (0.25, 0.5, 0.73, 1.37, 1.5, 2.0, 3.0)] + \
                [(199, 139), (201, 141), (201, 139), (199, 141), (200, 280), (400, 140), (100, 70), (150, 105), (200, 140)]:
            boxes.append((W, H, (300.0, 200.0, 200.0, 140.0), 0.0, size[0], size[1], size in ((100, 70), (150, 105))))
        for angle in (10.0, -33.0, 90.0, -90.0, 180.0):
            for scale in (0.31, 0.5, 0.731, 1.0, 1.37, 2.0):
                boxes.append((W, H, (300.0, 200.0, 160.0, 110.0), angle, round(160 * scale), round(110 * scale), False))
        for angle in (0.3, 3.0, -20.0, 45.0, 123.4):
            for where in ("whole picture", "bottom right", "top left"):
                for scale in (0.31, 0.731, 0.9, 1.0, 1.37):
                    wide = im.max_box_width(W, H, 1.5, angle) * (1.0 if where == "whole picture" else 0.8)
                    high = wide / 1.5
                    ex, ey = im.box_extent(wide, high, angle)
                    ecx, ecy = {"whole picture": (W / 2, H / 2), "bottom right": (W - ex, H - ey), "top left": (ex, ey)}[where]
                    boxes.append((W, H, (ecx, ecy, wide, high), angle, round(wide * scale), round(high * scale), False))
        boxes.append((W, H, (300.0, 200.0, 120.0, 80.0), 90.0, 120, 80, False))
        boxes.append((W, H, (300.0, 200.0, 120.0, 80.0), 0.0, 240, 160, False))
        boxes.append((W, H, (300.0, 200.0, 120.0, 80.0), 1e-5, 240, 160, False))

        cases = []
        for sw, sh, box, angle, out_w, out_h, linear in boxes:
            cx, cy, w, h = box
            e = {"sw": sw, "sh": sh, "box": list(box), "angle": angle, "out_w": out_w, "out_h": out_h,
                 "linear": linear, "level": bool(im.is_level(angle)),
                 "extent": list(im.box_extent(w, h, angle)),
                 "axis_crop": list(im.axis_crop_pixels(box, sw, sh)),
                 "shrinks": bool(im._turn_shrinks(w, out_w))}
            scale = out_w / w
            e["turn_area"] = None
            e["turn_area_error"] = text_of(lambda: e.__setitem__("turn_area", list(im._turn_area(sw, sh, box, angle, scale))))
            e["turn_shrink"] = None
            e["turn_shrink_error"] = text_of(
                lambda: e.__setitem__("turn_shrink", list(im._turn_shrink(sw, sh, box, angle, scale))))
            e["copy_bytes"] = None
            e["copy_bytes_error"] = text_of(
                lambda: e.__setitem__("copy_bytes", im._turn_copy_bytes(sw, sh, box, angle, out_w)))
            # _native_turned: the calls it makes.
            del calls[:]
            e["turned_error"] = text_of(
                lambda: im._native_turned(picture(sw, sh), box, angle, out_w, out_h, linear, 4, None, None))
            e["turned"] = list(calls)
            # _native_resized of the level crop, as export_image passes it.
            x, y, vw, vh = im.axis_crop_pixels(box, sw, sh)
            del calls[:]
            im._native_resized(picture(sw, sh)[y:y + vh, x:x + vw], out_w, out_h, linear, 4, None, None)
            e["resized"] = list(calls)
            cases.append(e)
    finally:
        native.resize, native.affine = real
    return cases


# --------------------------------------------------------------------------------------
# settings
# --------------------------------------------------------------------------------------

def typed(d):
    """A settings dict as [name, type, value] in its own order."""
    return [[k, type(v).__name__, v] for k, v in d.items()]


def make_settings(np, formats, jpeg_parallel, tifffile):
    table = []
    for key, f in formats.SAVE.items():
        table.append({"key": f.key, "label": f.label, "ext": f.ext, "saver": f.saver, "quality": f.quality,
                      "lossless": f.lossless, "icc": f.icc, "lossless_icc": f.lossless_icc,
                      "max_side": f.max_side, "max_pixels": f.max_pixels, "lossy_max_pixels": f.lossy_max_pixels,
                      "memory": float(f.memory), "memory_lossless": float(f.memory_lossless),
                      "can_cancel": f.can_cancel, "note": f.note, "name": f.name,
                      "saver_now": formats.saver(f),
                      "carries": [f.carries_profile(False), f.carries_profile(True)],
                      "working": [[raw, ll, float(f.working_memory(raw, ll))]
                                  for raw in (0, 1, 3, 720_000, 233_280_000, 10**12) for ll in (False, True)]})
    names = ("foo.jpg", "a.JPEG", "b.Jpe", "c.jfif", "d.tiff", "e.TIF", "f.fit", "g.fts", "h.j2k", "i.wdp", "j.hdp",
             "k.png", "l.webp", "m.jxl", "n.avif", "o.jp2", "p.jxr", "q.gif", "r.bmp", "s.tga", "t.qoi", "u.ppm",
             "v.fits", "w.pdf", "x.ico", "noext", ".png", "..png", "a..png", "dir.png\\file", "dir.png/file",
             "C:.png", "C:..png", "x.raw", "x.PNG ", "x.png.part", "\\\\server\\share\\a.tif", "a.ÄPNG", "a.\u212aB")
    q_range = list(range(0, 102)) + [0.5, 1.5, 29.9, 30.0, 30.1, 69.99, 97.5, 99.999, 100.5, -5, 250]
    nq = {key: [[q, formats.native_quality(key, q)] for q in q_range] for key in formats.NATIVE_QUALITY}
    settings = {"jpeg": [], "jpeg_parallel": [], "webp": [], "avif": [], "jxl": [], "jxl_distance": [],
                "jxr": [], "pdf": []}
    for q in range(0, 102):
        for pixels in (0, 1, 50_000_000, 50_000_001, 10**10):
            settings["jpeg"].append([q, pixels, typed(formats.jpeg_settings(q, pixels))])
            settings["jpeg_parallel"].append([q, pixels, typed(formats.jpeg_parallel_settings(q, pixels))])
        for lossless in (False, True):
            settings["webp"].append([q, lossless, typed(formats.webp_settings(q, lossless))])
            settings["avif"].append([q, lossless, typed(formats.avif_settings(q, lossless))])
            settings["jxl"].append([q, lossless, typed(formats.jxl_settings(q, lossless))])
        settings["jxl_distance"].append([q, formats.jxl_distance(q)])
        settings["jxr"].append([q, typed(formats.jxr_settings(q))])
        settings["pdf"].append([q, typed(formats.pdf_settings(q))])
    strip_rows = [formats.tiff_strip_rows(w) for w in range(1, 70001)]
    rng = np.random.default_rng(2508)
    ppis = [72.4, 300.0, 1000 / 3, 2.54, 96.0, 72.0, 1.0, 25_400_000.0, 101_600.0, 4_294_967.295, 4_294_967.296,
            0.5, 1e-3, 123456.789]
    ppis += [float(v) for v in np.exp(rng.uniform(0.0, math.log(25_400_000.0), 1500))]
    ppis += [float(round(v, 3)) for v in rng.uniform(1.0, 2000.0, 500)]
    rational = [[p, list(tifffile.rational(p))] for p in ppis]
    exif = [[p, jpeg_parallel._exif_resolution(p).hex()] for p in ppis]
    return {
        "save": table,
        "ext_to_key": dict(formats.EXT_TO_KEY),
        "format_for_path": [[n, getattr(formats.format_for_path(n), "key", None)] for n in names],
        "streamed": list(formats.STREAMED), "banded": list(formats.BANDED),
        "constants": {"JPEG_OPTIMIZE_FROM": formats.JPEG_OPTIMIZE_FROM, "JPEG_OPTIMIZE_MAX": formats.JPEG_OPTIMIZE_MAX,
                      "PNG_LEVEL": formats.PNG_LEVEL, "PNG_EFFORT": formats.PNG_EFFORT,
                      "TIFF_CLASSIC_MAX": formats.TIFF_CLASSIC_MAX, "WEBP_LOSSLESS_Q": formats.WEBP_LOSSLESS_Q,
                      "JP2_CHECK_MAX": formats.JP2_CHECK_MAX, "JXL_EFFORT": formats.JXL_EFFORT,
                      "JXL_LOSSLESS_EFFORT": formats.JXL_LOSSLESS_EFFORT, "AVIF_EFFORT": formats.AVIF_EFFORT,
                      "AVIF_LOSSLESS_EFFORT": formats.AVIF_LOSSLESS_EFFORT, "JP2_SAMPLE": formats.JP2_SAMPLE,
                      "JXR_NARROW": formats.JXR_NARROW, "JXR_NARROW_LEVEL": formats.JXR_NARROW_LEVEL},
        "q_knots": list(formats.Q_KNOTS),
        "native_quality_table": {k: [float(v) for v in t] for k, t in formats.NATIVE_QUALITY.items()},
        "native_quality": nq,
        "settings": settings,
        "tiff_strip_rows": strip_rows,
        "rational": rational,
        "exif_resolution": exif,
    }


def make_dqt(np, imagecodecs, jpeg_parallel):
    out = []
    for q in range(1, 101):
        probe = imagecodecs.jpeg8_encode(np.zeros((8, 8, 3), np.uint8), level=q, optimize=False, subsampling="444")
        tables = [probe[a:b].hex() for marker, a, b in jpeg_parallel._segments(probe) if marker == 0xDB]
        out.append({"q": q, "dqt": tables})
    return out


def make_jpeg(out, np, jpeg_parallel):
    folder = os.path.join(out, "jpeg")
    os.makedirs(folder)
    rng = np.random.default_rng(2512)
    cases = []

    def picture(h, w):
        yy, xx = np.mgrid[0:h, 0:w]
        px = np.stack([128 + 100 * np.sin(xx / 37.0 + yy / 51.0), 128 + 90 * np.cos(xx / 23.0 - yy / 41.0),
                       128 + 60 * np.sin((xx + yy) / 17.0)], -1)
        return np.clip(px + rng.normal(0, 9, px.shape), 0, 255).astype(np.uint8)

    def put(name, arr, quality=90, subsampling="444", icc=None, ppi=300.0):
        arr = np.ascontiguousarray(arr, np.uint8)
        with open(os.path.join(folder, name + ".raw"), "wb") as fh:
            fh.write(arr.tobytes())
        if icc is not None:
            with open(os.path.join(folder, name + ".icc"), "wb") as fh:
                fh.write(icc)
        path = os.path.join(folder, name + ".jpg")
        info = jpeg_parallel.encode(arr, path, quality=quality, subsampling=subsampling, icc=icc, ppi=ppi,
                                    threads=4, optimize=True)
        with open(path, "rb") as fh:
            data = fh.read()
        cases.append({"name": name, "width": arr.shape[1], "height": arr.shape[0], "quality": quality,
                      "subsampling": subsampling, "icc": icc is not None, "ppi": ppi, "bytes": len(data),
                      "sha256": sha(data), "strips": info["strips"], "strip_rows": info["strip_rows"],
                      "restart_interval": info["restart_interval"], "optimized": info["optimized"]})

    small = picture(301, 401)
    for q in (1, 2, 25, 49, 50, 51, 75, 90, 95, 98, 100):
        put(f"q{q}", small, quality=q)
    for h, w in ((1, 1), (8, 8), (9, 17), (16, 16), (7, 300), (31, 47), (17, 1)):
        for sub in ("444", "422", "420"):
            put(f"size_{w}x{h}_{sub}", picture(h, w), subsampling=sub)
    for sub in ("422", "420"):
        put(f"small_{sub}", small, subsampling=sub)
        put(f"small_{sub}_q100", small, quality=100, subsampling=sub)
    for ppi in (72.4, 101_600.0, 4_294_967.295, 4_294_967.296, 25_400_000.0, 1e-4, None):
        put(f"ppi_{ppi}", picture(24, 40), ppi=ppi)
    icc_one = rng.integers(0, 256, 65_519, dtype=np.uint8).tobytes()
    icc_two = rng.integers(0, 256, 65_520, dtype=np.uint8).tobytes()
    icc_three = rng.integers(0, 256, 140_001, dtype=np.uint8).tobytes()
    put("icc_one_chunk", picture(24, 40), icc=icc_one)
    put("icc_two_chunks", picture(24, 40), icc=icc_two)
    put("icc_three_chunks_420", picture(24, 40), icc=icc_three, subsampling="420")
    # Several strips (2000 wide: 43 MCU rows a strip, 4:2:0 21), then enough of them (from 32) to be sampled.
    strips = picture(1000, 2000)
    for sub in ("444", "422", "420"):
        put(f"strips_{sub}", strips, subsampling=sub)
    put("sampled_444", picture(260, 43691))
    put("sampled_420", picture(530, 21846), subsampling="420")
    dump(os.path.join(folder, "index.json"), cases)
    return len(cases)


def make_lzw(out, np, imagecodecs):
    folder = os.path.join(out, "lzw")
    os.makedirs(folder)
    rng = np.random.default_rng(2511)
    cases = []

    def put(name, arr, delta):
        arr = np.ascontiguousarray(arr, np.uint8)
        data = imagecodecs.delta_encode(arr, axis=-2) if delta else arr
        enc = imagecodecs.lzw_encode(np.ascontiguousarray(data).tobytes())
        with open(os.path.join(folder, name + ".in"), "wb") as fh:
            fh.write(arr.tobytes())
        with open(os.path.join(folder, name + ".lzw"), "wb") as fh:
            fh.write(enc)
        cases.append({"name": name, "shape": list(arr.shape), "delta": delta, "in_sha256": sha(arr.tobytes()),
                      "lzw_sha256": sha(enc), "lzw_bytes": len(enc)})

    for n in (0, 1, 2, 3, 255, 256, 257, 4093, 4094, 4095, 4096, 4097, 8190, 12000, 100_000):
        put(f"random_{n}", rng.integers(0, 256, n, dtype=np.uint8), False)
        put(f"flat_{n}", np.full(n, 77, np.uint8), False)
    for n in (1, 2, 85, 1365, 1366, 4096):
        put(f"random_rows_{n}", rng.integers(0, 256, (3, n, 3), dtype=np.uint8), True)
    w = 1024
    x = np.arange(w)
    grad = np.stack([np.broadcast_to((x + y) % 256, (w,)) for y in range(128)]).astype(np.uint8)
    put("gradient", np.repeat(grad[:, :, None], 3, 2), True)
    yy, xx = np.mgrid[0:256, 0:700]
    photo = np.stack([128 + 100 * np.sin(xx / 37.0 + yy / 51.0), 128 + 90 * np.cos(xx / 23.0 - yy / 41.0),
                      128 + 60 * np.sin((xx + yy) / 17.0)], -1)
    photo = np.clip(photo + rng.normal(0, 6, photo.shape), 0, 255).astype(np.uint8)
    put("photo", photo, True)
    put("flat_rows", np.full((512, 1365, 3), 200, np.uint8), True)
    put("random_4mb", rng.integers(0, 256, (512, 1365, 3), dtype=np.uint8), True)
    # imagecodecs' compression-ratio check (every 10,000 input bytes; a ClearCode when the
    # ratio got no better): streams of mixed runs and noise, where it fires before the table
    # is full, and streams past 0x7FFFFF bytes, where the ratio is in / (out >> 8).
    mix = np.random.default_rng(2514)
    for i, (n, p) in enumerate([(22_207, 0.3), (40_075, 0.6), (44_525, 0.8), (59_366, 0.5), (300_000, 0.7)]):
        a = mix.integers(0, 256, n, dtype=np.uint8)
        a[mix.random(n) < p] = 7
        put(f"ratio_mixed_{i}", a, False)
    a = mix.integers(0, 256, (512, 1365, 3), dtype=np.uint8)
    a[:, :600] = 90
    a[200:300] = 40
    put("ratio_rows_4mb", a, True)
    a = mix.integers(0, 256, 9_000_000, dtype=np.uint8)
    a[mix.random(a.size) < 0.9] = 3
    put("ratio_9mb", a, False)
    put("ratio_9mb_flat", np.zeros(9_000_000, np.uint8), False)
    dump(os.path.join(folder, "index.json"), cases)

    # Many short streams in one pack (edges.in / edges.lzw, lengths in edges.json): every
    # length from 0 bits' worth up, so the last code lands on every bit of a byte (a stream
    # that ends on a byte boundary still gets a zero byte), and lengths around the first
    # and second full table (the last code can fill it: no ClearCode then, EOI at 12 bits).
    pack_in, pack_out, lengths = [], [], []
    lens = [(n, 256) for n in range(0, 300)] + [(n, 4) for n in range(0, 300)] + [(n, 4) for n in range(700, 760)]
    lens += [(n, 256) for n in range(3900, 4000)] + [(n, 256) for n in range(7860, 7920)]
    lens += [(n, 2) for n in range(0, 200)]
    for n, alphabet in lens:
        data = rng.integers(0, alphabet, n, dtype=np.uint8).tobytes()
        enc = bytes(imagecodecs.lzw_encode(data))
        pack_in.append(data)
        pack_out.append(enc)
        lengths.append([n, alphabet, len(enc)])
    with open(os.path.join(folder, "edges.in"), "wb") as fh:
        fh.write(b"".join(pack_in))
    with open(os.path.join(folder, "edges.lzw"), "wb") as fh:
        fh.write(b"".join(pack_out))
    dump(os.path.join(folder, "edges.json"), {"cases": lengths, "in_sha256": sha(b"".join(pack_in)),
                                              "lzw_sha256": sha(b"".join(pack_out))})
    return len(cases) + len(lengths)


def make_tiff(out, np, formats, tifffile):
    """Whole files: formats.save_array's tifffile.imwrite call, without the Software tag
    (software=False; PHASE2_DESIGN D1), for the layouts the native writer must match:
    classic and BigTIFF, one strip and several, StripByteCounts SHORT, LONG or the
    offsets' type, profiles inline (<= 4 or 8 bytes), odd and even, none."""
    folder = os.path.join(out, "tiff")
    os.makedirs(folder)
    rng = np.random.default_rng(2513)
    cases = []

    def picture(h, w, noise=6):
        yy, xx = np.mgrid[0:h, 0:w]
        px = np.stack([128 + 100 * np.sin(xx / 37.0 + yy / 51.0), 128 + 90 * np.cos(xx / 23.0 - yy / 41.0),
                       128 + 60 * np.sin((xx + yy) / 17.0)], -1)
        return np.clip(px + rng.normal(0, noise, px.shape), 0, 255).astype(np.uint8)

    def put(name, arr, icc, ppi, bigtiff, rows=None):
        arr = np.ascontiguousarray(arr, np.uint8)
        h, w = arr.shape[:2]
        rows = formats.tiff_strip_rows(w) if rows is None else rows
        with open(os.path.join(folder, name + ".raw"), "wb") as fh:
            fh.write(arr.tobytes())
        if icc is not None:
            with open(os.path.join(folder, name + ".icc"), "wb") as fh:
                fh.write(icc)
        path = os.path.join(folder, name + ".tif")
        tifffile.imwrite(path, arr, photometric="rgb", compression="lzw", predictor=True, rowsperstrip=rows,
                         maxworkers=2, iccprofile=icc, resolution=(ppi, ppi), resolutionunit="INCH",
                         metadata=None, bigtiff=bigtiff, software=False)
        with open(path, "rb") as fh:
            data = fh.read()
        cases.append({"name": name, "width": w, "height": h, "rows_per_strip": rows, "icc": icc is not None,
                      "ppi": ppi, "bigtiff": bigtiff, "bytes": len(data), "sha256": sha(data)})

    icc101 = rng.integers(0, 256, 101, dtype=np.uint8).tobytes()
    icc_big = rng.integers(0, 256, 3000, dtype=np.uint8).tobytes()
    for big in (False, True):
        tag = "big" if big else "classic"
        put(f"{tag}_7x5_icc3", picture(5, 7), b"abc", 72.4, big)
        put(f"{tag}_7x5_icc4", picture(5, 7), b"abcd", 300.0, big)
        put(f"{tag}_7x5_icc8", picture(5, 7), b"abcdefgh", 300.0, big)
        put(f"{tag}_7x5_icc9", picture(5, 7), b"abcdefghi", 300.0, big)
        put(f"{tag}_7x5_no_icc", picture(5, 7), None, 96.0, big)
        put(f"{tag}_1x1", picture(1, 1), icc101, 1.0, big)
        put(f"{tag}_1x1100_short", picture(1100, 1), icc101, 1000 / 3, big)
        put(f"{tag}_4x1030_short", picture(1030, 4), icc_big, 2.54, big)
        put(f"{tag}_5x1030_long", picture(1030, 5), icc_big, 25_400_000.0, big)
        put(f"{tag}_7x32_two_short_strips", picture(32, 7), icc101, 72.0, big, rows=16)
        put(f"{tag}_7x40_three_short_strips", picture(40, 7), icc101, 72.0, big, rows=16)
        put(f"{tag}_401x300", picture(300, 401), icc_big, 300.0, big)
        put(f"{tag}_2000x1100_noise", picture(1100, 2000, noise=60), icc101, 101_600.0, big)
    put("classic_flat", np.full((700, 900, 3), 77, np.uint8), icc101, 123456.789, False)
    put("classic_random", rng.integers(0, 256, (600, 700, 3), dtype=np.uint8), icc_big, 4_294_967.295, False)
    dump(os.path.join(folder, "index.json"), cases)
    return len(cases)


# --------------------------------------------------------------------------------------
# target
# --------------------------------------------------------------------------------------

SPLIT = ("a.png", r"C:\x\a.png", "C:/x/a.png", "C:\\x\\", r"C:\x\\a.png", "C:\\", "C:", "C:a.png", r"\a.png",
         r"\\server\share", "\\\\server\\share\\", r"\\server\share\a\b.tif", r"\\?\C:\x\a.png",
         r"\\?\UNC\server\share\a.png", r"\\.\C:\a.png", r"x/y\z.jpg", "x//", "", "/", r"C:\x/\/a b.png",
         r"\\server", r"\\?\C:", "a/", r"C:\x\..\y.png")


def make_target(im):
    """imaging._check_target and _replace in a scratch folder (shown as <dir>), and ntpath.split."""
    import ntpath
    import stat
    import tempfile
    import time
    base = tempfile.mkdtemp(prefix="dfv-make-export-")
    cases = {}

    def scrub(text):
        if text is None:
            return None
        for form in sorted({base, im.long_path(base), os.path.abspath(base)}, key=len, reverse=True):
            text = text.replace(form, "<dir>")
        return text

    def put(path, data=b"old"):
        with open(path, "wb") as fh:
            fh.write(data)

    try:
        p = lambda *names: os.path.join(base, *names)   # noqa: E731
        os.makedirs(p("a folder.png"))
        cases["folder"] = scrub(text_of(lambda: im._check_target(p("a folder.png"))))
        cases["missing"] = scrub(text_of(lambda: im._check_target(p("no such folder", "a.png"))))
        put(p("ro.png"))
        os.chmod(p("ro.png"), stat.S_IREAD)
        cases["read_only"] = scrub(text_of(lambda: im._check_target(p("ro.png"))))
        put(p("ro.png.part"), b"new")
        cases["replace_read_only"] = scrub(text_of(lambda: im._replace(p("ro.png.part"), p("ro.png"))))
        cases["replace_read_only_part_left"] = os.path.exists(p("ro.png.part"))
        os.chmod(p("ro.png"), stat.S_IWRITE | stat.S_IREAD)
        put(p("held.jpg"))
        with open(p("held.jpg"), "rb"):
            cases["held"] = scrub(text_of(lambda: im._check_target(p("held.jpg"))))
            cases["held_part_left"] = os.path.exists(p("held.jpg.part"))
            put(p("held.jpg.part"), b"new")
            cases["replace_held"] = scrub(text_of(lambda: im._replace(p("held.jpg.part"), p("held.jpg"))))
            cases["replace_held_part_left"] = os.path.exists(p("held.jpg.part"))
        with open(p("held.jpg"), "rb") as fh:
            cases["replace_held_old_kept"] = fh.read() == b"old"
        put(p("own.jpg"))
        cases["reading"] = scrub(text_of(lambda: im._check_target(p("own.jpg"), p("own.jpg"))))
        put(p("other.jpg"))
        cases["reading_other"] = scrub(text_of(lambda: im._check_target(p("own.jpg"), p("other.jpg"))))
        os.makedirs(p("blocked.png.part"))
        cases["part_is_folder"] = scrub(text_of(lambda: im._check_target(p("blocked.png"))))
        cases["fine"] = scrub(text_of(lambda: im._check_target(p("fine.png"))))
        put(p("stale.png.part"), b"junk")
        cases["stale_part"] = scrub(text_of(lambda: im._check_target(p("stale.png"))))
        cases["stale_part_left"] = os.path.exists(p("stale.png.part"))
        # A stale .part that is hidden: open(part, "wb") (CREATE_ALWAYS) is refused.
        put(p("hidden.png.part"), b"junk")
        subprocess.run(["attrib", "+h", p("hidden.png.part")], check=True, capture_output=True)
        cases["hidden_part"] = scrub(text_of(lambda: im._check_target(p("hidden.png"))))
        cases["hidden_part_left"] = os.path.exists(p("hidden.png.part"))
        subprocess.run(["attrib", "-h", p("hidden.png.part")], check=True, capture_output=True)
        long_name = "n" * 230 + ".tif"
        cases["long"] = scrub(text_of(lambda: im._check_target(p(long_name))))
        cases["long_missing"] = scrub(text_of(lambda: im._check_target(p("missing" * 30, "a.tif"))))
    finally:
        for root, dirs, files in os.walk(base):
            for f in files:
                os.chmod(im.long_path(os.path.join(root, f)), stat.S_IWRITE | stat.S_IREAD)
        shutil.rmtree(im.long_path(base))
    split = [[q, *ntpath.split(q)] for q in SPLIT]
    return {"cases": cases, "split": split}


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--out", default=DEFAULT_OUT, help="folder to write into (default: %(default)s)")
    parser.add_argument("--srgb-source", action="store_true",
                        help="also write srgb.icc into native/dfv_engine/src/export/ (the committed copy)")
    args = parser.parse_args()
    out = os.path.abspath(args.out)

    running = benchmark_processes()
    if running:
        print("make_export.py: a benchmark is running, so no fixtures are made now (PHASE1_DESIGN.md §0.1):",
              file=sys.stderr)
        for pid, command in running:
            print(f"  {pid}  {command}", file=sys.stderr)
        return REFUSED

    sys.path.insert(0, REPO)
    import numpy as np
    import imagecodecs
    import tifffile
    import formats
    import imaging as im
    import jpeg_parallel
    import native
    if not (native.available and native.extras):
        raise SystemExit(f"make_export.py: dfv_core.dll is needed ({native.why_unavailable})")

    if os.path.isdir(out):
        if os.listdir(out) and not os.path.exists(os.path.join(out, "index.json")):
            raise SystemExit(f"make_export.py: {out} holds files this script did not write; not touching it")
        shutil.rmtree(out)
    os.makedirs(out)
    dump(os.path.join(out, "index.json"), {})   # (marks the folder as this script's until the end)

    srgb = im.srgb_profile_bytes()
    with open(os.path.join(out, "srgb.icc"), "wb") as fh:
        fh.write(srgb)
    if args.srgb_source:
        with open(SOURCE_ICC, "wb") as fh:
            fh.write(srgb)
        print(f"wrote {SOURCE_ICC}")

    dump(os.path.join(out, "check_size.json"), make_check_size(im, formats))
    print("check_size.json")
    dump(os.path.join(out, "memory.json"), make_memory(im, formats))
    print("memory.json")
    dump(os.path.join(out, "colour_plan.json"), make_colour_plan(out, im, formats))
    print("colour_plan.json")
    dump(os.path.join(out, "geometry.json"), make_geometry(np, im, native))
    print("geometry.json")
    dump(os.path.join(out, "settings.json"), make_settings(np, formats, jpeg_parallel, tifffile))
    print("settings.json")
    dump(os.path.join(out, "target.json"), make_target(im))
    print("target.json")
    dump(os.path.join(out, "dqt.json"), make_dqt(np, imagecodecs, jpeg_parallel))
    print("dqt.json")
    print(f"lzw/: {make_lzw(out, np, imagecodecs)} cases")
    print(f"jpeg/: {make_jpeg(out, np, jpeg_parallel)} cases")
    print(f"tiff/: {make_tiff(out, np, formats, tifffile)} cases")

    import PIL
    dump(os.path.join(out, "index.json"), {
        "srgb_icc": {"bytes": len(srgb), "sha256": sha(srgb)},
        "versions": {"numpy": np.__version__, "imagecodecs": imagecodecs.__version__,
                     "tifffile": tifffile.__version__, "Pillow": PIL.__version__},
    })
    print(f"srgb.icc: {len(srgb)} bytes, sha256 {sha(srgb)}")
    if out == DEFAULT_OUT:
        import make_rich                        # the rich readers' fixtures, beside make.py's
        make_rich.main([])
        import make_tiff as made_tiff           # TIFFs of several pages, and of every compression
        made_tiff.main([])
    return 0


if __name__ == "__main__":
    sys.exit(main())
