"""Have other programs read the files of make_more.py, and the native program read theirs (P6-F17).

    .venv\\Scripts\\python.exe native\\dfv_engine\\tests\\fixtures\\check_more.py [kind ...]

Run by hand, after make.py and a release build. It uses what this PC has: ImageMagick's library as vipsdisp brings it
along, GraphicsMagick's as Inkscape does, ffmpeg, Pillow, imagecodecs and Windows (nothing of them is in the program).
For every file it prints how many levels each of them is off the picture that make_more.py says it holds ("-": it doesn't
read it; "other size": it leaves it lying). What must agree is asserted: AGREE, by the kind.
"""
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.abspath(os.path.join(HERE, "..", "..", "..", ".."))
FOLDER = os.path.join(REPO, "native", "target", "fixtures", "more")
APP = os.environ.get("DFV_APP", os.path.join(REPO, "native", "target", "release", "dfv_app.exe"))
HOME = os.path.expanduser("~")
VIPS = os.path.join(HOME, "AppData", "Local", "Programs", "vipsdisp", "bin")
GM = r"C:\Program Files\Inkscape\bin"
SYSTEM = r";C:\Windows\System32;C:\Windows"

if len(sys.argv) > 1 and sys.argv[1] == "--gm":         # a process of its own: GraphicsMagick's command line
    import ctypes
    os.add_dll_directory(GM)
    os.environ["PATH"] = GM + SYSTEM
    library = ctypes.CDLL(os.path.join(GM, "libGraphicsMagick-3.dll"))
    words = [b"gm"] + [a.encode() for a in sys.argv[2:]]
    library.InitializeMagick(b"gm")
    sys.exit(library.GMCommand(len(words), (ctypes.c_char_p * (len(words) + 1))(*words, None)))

PATH = os.environ["PATH"]
os.environ["PATH"] = VIPS + SYSTEM                      # (before all else: other modules' libraries have the same names)
os.add_dll_directory(VIPS)
sys.modules["_libvips"] = None
import pyvips                                           # noqa: E402
import ctypes                                           # noqa: E402
import glob                                             # noqa: E402
import json                                             # noqa: E402
import re                                               # noqa: E402
import subprocess                                       # noqa: E402
import tempfile                                         # noqa: E402

import numpy as np                                      # noqa: E402
from PIL import Image                                   # noqa: E402

os.environ["PATH"] = PATH
FFMPEG = next(iter(glob.glob(os.path.join(HOME, "AppData", "Local", "Microsoft", "WinGet", "Packages", "Gyan.FFmpeg*", "*", "bin", "ffmpeg.exe"))), None)
TMP = tempfile.TemporaryDirectory()


def tmp(name):
    return os.path.join(TMP.name, name)


def eight(a, name=""):
    """Whatever a program gave, as RGB on white with fractions of levels."""
    a = np.asarray(a)
    a = a.astype(float) / (257 if a.dtype.itemsize > 1 else 1)
    a = a[..., None] if a.ndim == 2 else a
    if a.shape[2] in (2, 4):
        # (ImageMagick's XCF reader says 0 for a layer without an opacity.)
        opacity = a[..., -1:] / 255
        a = a[..., :-1] if name.endswith(".xcf") and not opacity.any() else a[..., :-1] * opacity + 255 * (1 - opacity)
    return np.repeat(a, 3, 2) if a.shape[2] == 1 else a


def imagemagick(path, size):
    return eight(pyvips.Image.magickload(path).numpy(), path)


def gm(*args):
    done = subprocess.run([sys.executable, __file__, "--gm", *args], capture_output=True, timeout=60)
    return done.stderr.decode(errors="replace").strip()


def graphicsmagick(path, size):
    out = tmp("gm.png")
    said = gm("convert", path + "[0]", out)
    if not os.path.exists(out):
        raise ValueError(said)
    with Image.open(out) as img:
        a = np.array(img if img.mode.startswith("I") else img.convert("RGBA"))
    os.remove(out)
    return eight(a.astype(np.uint16) if a.dtype == np.int32 else a)


def ffmpeg(path, size):
    done = subprocess.run([FFMPEG, "-nostdin", "-v", "error", "-i", path, "-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "rgba", "-"], capture_output=True, timeout=60)
    if len(done.stdout) != size[0] * size[1] * 4:
        raise ValueError(done.stderr.decode(errors="replace"))
    return eight(np.frombuffer(done.stdout, np.uint8).reshape(*size, 4))


def ours(path):
    """RGB, 8 bits, of the native program."""
    out = tmp("ours.raw")
    done = subprocess.run([APP, "decode", path, "--raw", out], capture_output=True, timeout=60)
    assert done.returncode == 0, (path, done.stdout, done.stderr)
    with open(tmp("ours.json"), encoding="utf-8") as fh:
        facts = json.load(fh)
    assert facts.get("error") is None, (path, facts["error"])
    return np.fromfile(out, np.uint8).reshape(facts["height"], facts["width"], 3).astype(int)


READERS = {"ImageMagick": imagemagick, "GraphicsMagick": graphicsmagick, "ffmpeg": ffmpeg}
# Which files at least one of them must read as they were meant, within so many levels.
AGREE = {"wbmp": (r".*", 0), "dpx": (r"dpx_(8|8_rows|8_grey|8_rgba|8_abgr|lies0|10.*|12.*|16.*)\.dpx", 1.6), "iff": (r"iff_(mask|grey|half|ham.|24|32|plain|pbm_plain)\..*", 0.5),
         "xcf": (r"xcf_(rle|v11|tiles|grey|grey_alpha|hidden)\.xcf", 0.5), "dicom": (r"dicom_(8|rgb|planes|j2k_rgb|jpeg_bare)\.dcm", 2),
         "pict": (r"pict_(32|32_wide|1|1_short|2|2_short|4_short|8|8_short|strips|jpeg)\.pict", 2)}


def by_others(wanted):
    with open(os.path.join(FOLDER, "more.json"), encoding="utf-8") as fh:
        files = [f for f in json.load(fh) if not wanted or f["kind"] in wanted]
    for f in files:
        path, size = os.path.join(FOLDER, f["name"]), (f["height"], f["width"])
        shown = np.fromfile(path + ".rgb", np.uint8).reshape(*size, 3).astype(int)
        line, best = [], 999
        for who, read in READERS.items():
            try:
                a = read(path, size)
            except Exception:                           # (whatever each of them says)
                line.append(f"{who} -")
                continue
            if a.shape != shown.shape:
                line.append(f"{who} other size")
                continue
            off = np.abs(a - shown).max()
            line.append(f"{who} {off:.1f}")
            best = min(best, off)
        print(f"{f['name']:24} {', '.join(line)}", flush=True)
        names, most = AGREE.get(f["kind"], ("", 0))
        assert best <= most or not re.fullmatch(names, f["name"]), f"{f['name']}: nobody reads it so"


def numbers():
    """ImageMagick shows no window: its numbers through ours (PS3.3 C.11.2.1.2.1) are what is meant."""
    for name in ("window", "bare", "headless", "lossless", "j2k", "frames"):
        path = os.path.join(FOLDER, f"dicom_{name}.dcm")
        v = pyvips.Image.magickload(path).numpy().astype(float).reshape(42, 61) * 4095 / 65535
        shown = np.clip((v - 999.5) / 599 + 0.5, 0, 1) * 255
        off = np.abs(shown - np.fromfile(path + ".rgb", np.uint8).reshape(42, 61, 3)[..., 0]).max()
        print(f"dicom_{name}.dcm: ImageMagick's numbers through the window, {off:.1f} levels off")
        assert off <= 1, name


def of_others(wanted):
    """Files that other programs write, and those that came with this PC."""
    rgb = np.fromfile(os.path.join(FOLDER, "dpx_8.dpx.rgb"), np.uint8).reshape(42, 61, 3)
    Image.fromarray(rgb).save(tmp("in.png"))
    two = np.where(rgb[..., 1:2] > 127, 255, 0).repeat(3, 2)
    vips = pyvips.Image.new_from_array(rgb)

    def by_im(name):
        with open(tmp(name), "wb") as fh:
            fh.write(vips.magicksave_buffer(format=name.split(".")[1]))

    def by_ffmpeg(name, *how):
        subprocess.run([FFMPEG, "-nostdin", "-v", "error", "-y", "-i", tmp("in.png"), "-frames:v", "1", *how, tmp(name)], check=True, timeout=60)

    made = []                                           # who, the kind, the file, how far it may be off
    for kind, most in (("dpx", 0), ("pict", 0)):
        by_im(f"im.{kind}")
        assert not (said := gm("convert", tmp("in.png"), tmp(f"gm.{kind}"))), said
        made += [("ImageMagick", kind, f"im.{kind}", most), ("GraphicsMagick", kind, f"gm.{kind}", most)]
    for form, most in (("rgb24", 0), ("gbrp10be", 1), ("gbrp12le", 1), ("rgb48be", 1), ("rgba", 0)):
        by_ffmpeg(f"ff_{form}.dpx", "-pix_fmt", form)
        made.append(("ffmpeg", "dpx", f"ff_{form}.dpx", most))
    for who, kind, name, most in made:
        if not wanted or kind in wanted:
            off = np.abs(ours(tmp(name)) - rgb).max()
            print(f"{kind} by {who} ({name}): {off} levels off")
            assert off <= most, name
    if not wanted or "wbmp" in wanted:
        # (Which of the colours are white is each program's own choice: black and white goes in.)
        Image.fromarray(two.astype(np.uint8)).save(tmp("two.png"))
        assert not (said := gm("convert", tmp("two.png"), tmp("gm.wbmp"))), said
        subprocess.run([FFMPEG, "-nostdin", "-v", "error", "-y", "-i", tmp("two.png"), "-frames:v", "1", tmp("ff.wbmp")], check=True, timeout=60)
        for name in ("gm.wbmp", "ff.wbmp"):
            assert np.array_equal(ours(tmp(name)), two), name
        print("wbmp by GraphicsMagick and ffmpeg: the same")
    if not wanted or "dicom" in wanted:
        numbers()
    if not wanted or "ani" in wanted:
        pointers(sorted(glob.glob(r"C:\Windows\Cursors\*.ani")))
    if not wanted or "eps" in wanted:
        previews()


def pointers(files):
    """Windows' own pointers, against Windows drawing them into memory."""
    user, gdi = ctypes.windll.user32, ctypes.windll.gdi32
    for lib, names in ((user, ("LoadImageW", "GetDC")), (gdi, ("CreateCompatibleDC", "CreateDIBSection", "SelectObject"))):
        for n in names:
            getattr(lib, n).restype = ctypes.c_void_p
    p = ctypes.c_void_p
    user.LoadImageW.argtypes = (p, ctypes.c_wchar_p, ctypes.c_uint, ctypes.c_int, ctypes.c_int, ctypes.c_uint)
    user.DrawIconEx.argtypes = (p, ctypes.c_int, ctypes.c_int, p, ctypes.c_int, ctypes.c_int, ctypes.c_uint, p, ctypes.c_uint)
    gdi.CreateCompatibleDC.argtypes = (p,)
    gdi.CreateDIBSection.argtypes = (p, p, ctypes.c_uint, ctypes.POINTER(p), p, ctypes.c_uint)
    gdi.SelectObject.argtypes = (p, p)
    dc = gdi.CreateCompatibleDC(None)
    same = 0
    for path in files:
        mine = ours(path)
        h, w = mine.shape[:2]
        bits = p()
        head = np.array([40, w, -h & 0xFFFFFFFF, 1 | 32 << 16, 0, 0, 0, 0, 0, 0, 0], np.uint32)
        dib = gdi.CreateDIBSection(dc, head.ctypes.data, 0, ctypes.byref(bits), None, 0)
        gdi.SelectObject(dc, dib)
        px = np.ctypeslib.as_array(ctypes.cast(bits, ctypes.POINTER(ctypes.c_uint8)), (h, w, 4))
        px[:] = 255
        pointer = user.LoadImageW(None, path, 2, w, h, 0x10)
        assert pointer and user.DrawIconEx(dc, 0, 0, pointer, w, h, 0, None, 3), path
        gdi.GdiFlush()
        off = np.abs(px[..., 2::-1].astype(int) - mine).max()
        print(f"{os.path.basename(path)}: {w}x{h}, {off} levels from Windows")
        same += off <= 2
    assert files and same == len(files), f"{same} of {len(files)} as Windows draws them"


def previews():
    """EPSI and EPS with a TIFF by GraphicsMagick, of a picture in black and white."""
    rgb = np.fromfile(os.path.join(FOLDER, "dpx_8.dpx.rgb"), np.uint8).reshape(42, 61, 3)
    two = np.where(rgb[..., 1:2] > 127, 255, 0).repeat(3, 2)
    Image.fromarray(two.astype(np.uint8)).save(tmp("two.png"))
    for kind in ("epi", "ept"):
        assert not (said := gm("convert", tmp("two.png"), f"{kind}:" + tmp(kind + ".eps"))), said
        assert np.array_equal(ours(tmp(kind + ".eps")), two), kind
        print(f"eps by GraphicsMagick ({kind}): the same")


if __name__ == "__main__":
    by_others(sys.argv[1:])
    of_others(sys.argv[1:])
