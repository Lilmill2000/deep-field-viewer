"""The program itself over all fixtures, on every system (PHASE6_DESIGN 7.2 and
9.1, P6-S5): `info`, `decode` and `convert` of dfv_app as it ships, against what
it answered on Windows when the values were recorded (sweep.txt and sweep.xz
beside the fixtures' scripts).

    python3 native/ci/sweep.py check PROGRAM [--report FILE]
    python  native\\ci\\sweep.py record PROGRAM

Each file must open or be refused as on Windows, in words that don't speak of
Windows elsewhere; the pixels of a lossless kind must be the same, those of a
lossy one within 2 levels. What is saved as PNG must have the pixels that were
decoded. What this system can't read yet (the kinds of NOT_YET, no other) must say
so ("... on Linux yet") and is listed. Then a picture is saved in every format the
program knows and read back. The fixtures have no camera RAW that is the program's
own to develop: three small ones are made here.
`check` ends with 1 when anything else comes out. A file that opens now and was
refused when the values were recorded is only told: `record` again then.

Python's own pixels are in the fixtures (NAME.rgb). Where the program's differ
from them on Windows (AVIF and JPEG XL have other decoders there), sweep.xz has
the difference.
"""
import argparse
import collections
import concurrent.futures
import hashlib
import json
import lzma
import os
import platform
import re
import struct
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
SCRIPTS = os.path.join(HERE, "..", "dfv_engine", "tests", "fixtures")
FIXTURES = os.path.abspath(os.environ.get("DFV_FIXTURES") or os.path.join(HERE, "..", "target", "fixtures"))
VALUES, APART = os.path.join(SCRIPTS, "sweep.txt"), os.path.join(SCRIPTS, "sweep.xz")

WITHIN = 2
# The kinds whose decoders may round otherwise on another processor or system.
LOSSY = {"avif", "heif", "jpegxl", "raw"}
# What `info` says of a picture ("path", "how" and "streamable" may be otherwise elsewhere).
FACTS = ("kind", "width", "height", "bits", "grey", "ppi", "icc_len", "profile", "turn")
# What may be missing, and in which words. Whoever brings one of them strikes it out: from then on it
# is a fault when it isn't read. HEIC needs Microsoft's extension on Windows and libheif on Linux, unless
# the build has `bundled-hevc`; macOS has ImageIO.
NOT_YET = {}
if sys.platform == "win32":
    NOT_YET["heif"] = re.compile("HEVC Video Extensions")
elif sys.platform.startswith("linux"):
    NOT_YET["heif"] = re.compile("Install libheif with its HEVC part")
# The formats that may be missing in "Saved and read back", on any system.
NOT_WRITTEN = set()
OF_WINDOWS = re.compile(r"\b(windows|microsoft|explorer|drives?|store|pc)\b", re.I)

# Saved and read back: formats that keep an 8-bit picture as it is, and those
# whose mean difference from it stays below so many levels (Windows: JPEG 2.6,
# JPEG XL 3.2, GIF 6.5; PPM and PFM keep 16 bits, which are shown another way than a PNG's, 0.25). The others are only written, and opened again.
EXACT = {("png", ""), ("tiff", ""), ("bmp", ""), ("tga", ""), ("qoi", ""), ("fits", ""), ("pam", ""),
         ("webp", "--lossless"), ("jxl", "--lossless"), ("jp2", "--lossless"), ("jxr", "--lossless"),
         ("pcx", ""), ("psd", ""), ("dds", ""), ("sgi", ""), ("jls", "")}
# (An AVIF without loss has 10 of the 16 bits of one of them, 0.06.)
NEAR = {"jpeg": 5, "webp": 5, "jxl": 5, "avif": 5, "avif --lossless": 0.1, "jp2": 5, "jxr": 5, "gif": 8, "ppm": 1, "pfm": 1}
# Damaged so that numbers far too large come out: what libjpeg-turbo makes of them differs between SSE2 and NEON.
# (On Windows the program decides, `check`: the one for x86-64 has SSE2 on Windows on Arm too.)
ON_ARM = sys.platform != "win32" and platform.machine().lower() in ("arm64", "aarch64")
ARMS_OWN = "jpeg_arith_cut60_eoi.jpg"
BY_THE_CPU = {ARMS_OWN} if ON_ARM else set()
# Shown as on Windows, but saved as PNG with other pixels: the most levels between that PNG and what is shown, and why. Seen in
# run 51746878826 on Linux and macOS on ARM (the same pixels on both) and on the Intel Mac (others again), never on Linux x64.
ARMS_SAVED = {"jxl_lossy_float.jxl": (1, "its 16 bits come from libjxl's floats, whose last bits are others on this processor")}
SAVED_BY_THE_CPU = dict(ARMS_SAVED) if ON_ARM or sys.platform == "darwin" else {}
# libjxl reckons with `rcpps`, a guess at 1/x whose last bits are the processor's maker's own. With an Intel's table of it (all
# 4,096 answers, from the runner with an i7-8700B) in place of an AMD's, the program on Windows makes the very same PNG as that Mac
# and the Linux machines with an Intel; all AMDs that were asked have one table. So a PNG may have these pixels too, on any system.
BY_INTELS_RCPPS = {"jxl_lossy_pq.jxl": "9f97d1a415cca362"}
# Arm's guess at 1/x (FRECPE) is another again, of eight bits, and the Architecture's own: the same on every Arm. With it in the place
# of `rcpps` the program for x86-64 makes these very pixels (P6-N3g), which run 52508592745 had from the program for Windows on Arm.
# (On the other Arms the picture is shown a level off in one place, so its PNG isn't compared.) Filled by `check`, for that program alone.
ARMS_FRECPE = {"jxl_lossy_pq.jxl": "7c225679accb92de"}
BY_FRECPE = {}
# Two odd JPEG XR files that only Windows' own codec reads, which stands behind ours there.
BY_ITS_CODEC = {} if sys.platform == "win32" else dict.fromkeys(("jxr_junk_pixels.jxr", "jxr_nch9a_uint16.jxr"), re.compile("jxr-native: "))
SOURCES = ("png_rgb8.png", "png_grey16.png", "jpeg_444.jpg")


def read(path):
    with open(path, "rb") as fh:
        return fh.read()


def dng(w, h, turn, askew):
    """A camera's picture (as tests/common/raws.rs makes them): waves of light in
    each colour over an RGGB sensor, with a bright corner. `askew`: its rows
    lie half a sample to the side and twice as far apart."""
    def packed(form, *values):
        return len(values), struct.pack(f"<{len(values)}{form}", *values)
    xyz = (32405, -15371, -4985, -9693, 18760, 416, 556, -2040, 10572)
    tags = [(254, 4, packed("I", 0)), (256, 4, packed("I", w)), (257, 4, packed("I", h)), (258, 3, packed("H", 16)),
            (259, 3, packed("H", 1)), (262, 3, packed("H", 32803)), (271, 2, (4, b"DFV\0")), (272, 2, (5, b"Test\0")),
            (273, 4, None), (274, 3, packed("H", turn)), (277, 3, packed("H", 1)), (278, 4, packed("I", h)),
            (279, 4, packed("I", w * h * 2)), (33421, 3, packed("H", 2, 2)), (33422, 1, (4, bytes((0, 1, 1, 2)))),
            (50706, 1, (4, bytes((1, 4, 0, 0)))), (50708, 2, (9, b"DFV Test\0")),
            *([(50711, 3, packed("H", 4))] if askew else []), (50714, 4, packed("I", 1000)), (50717, 4, packed("I", 15000)),
            *([(50718, 5, (2, struct.pack("<4I", 1, 1, 2, 1)))] if askew else []),
            (50721, 10, (9, struct.pack("<18i", *(n for v in xyz for n in (v, 10000))))),
            (50728, 5, (3, struct.pack("<6I", *[1] * 6))), (50778, 3, packed("H", 21))]
    after_at = 8 + 2 + 12 * len(tags) + 4
    data_at = after_at + sum(len(v[1]) + len(v[1]) % 2 for _, _, v in tags if v and len(v[1]) > 4)
    head, after = b"II*\0\x08\0\0\0" + struct.pack("<H", len(tags)), b""
    for tag, kind, v in tags:
        count, value = v or packed("I", data_at)
        if len(value) > 4:
            where = struct.pack("<I", after_at + len(after))
            after += value + b"\0" * (len(value) % 2)
        else:
            where = value.ljust(4, b"\0")
        head += struct.pack("<HHI", tag, kind, count) + where

    def wave(at, length):       # 0 to 1024 and back: whole numbers, the same everywhere
        at %= length
        return min(at, length - at) * 2048 // length

    def light(x, y):
        colour = (x & 1) + (y & 1)
        far = wave(x * (3 + colour) + y * 2, 150 + 40 * colour) * wave(y * 3 + x * colour, 210) // 200
        return 1000 + min(14000, far + (9000 if x < w // 5 and y < h // 5 else 200))
    return head + b"\0" * 4 + after + struct.pack(f"<{w * h}H", *(light(x, y) for y in range(h) for x in range(w)))


RAWS = {"made.dng": (240, 160, 1, False), "made_turned.dng": (160, 120, 6, False), "made_askew.dng": (160, 80, 1, True)}


NO_PICTURES = {"index.json", "fax.json", "fax_rows.bin", "fax_strips.bin", "jls_own.bin", "jls_many.bin"}


def files(folder):
    """{name: path} of all to be opened."""
    out = {f: os.path.join(FIXTURES, f) for f in sorted(os.listdir(FIXTURES)) if os.path.isfile(os.path.join(FIXTURES, f))
           and not f.endswith((".expect.json", ".rgb", ".samples")) and f not in NO_PICTURES}
    os.mkdir(os.path.join(folder, "raws"))
    for name, how in RAWS.items():
        out[name] = os.path.join(folder, "raws", name)
        with open(out[name], "wb") as fh:
            fh.write(dng(*how))
    return out


def short(data):
    return hashlib.sha256(data).hexdigest()[:16]


def ask(program, *args):
    r = subprocess.run([program, *args], capture_output=True, stdin=subprocess.DEVNULL, timeout=300)
    return r.returncode, r.stdout.decode("utf-8", "replace"), r.stderr.decode("utf-8", "replace")


def largest(a, b):
    """The largest difference of two pictures, 999 when they have other sizes."""
    if len(a) != len(b):
        return 999
    most, step = 0, 4096
    for i in range(0, len(a), step):
        x, y = a[i:i + step], b[i:i + step]
        if x != y:
            most = max(most, max(abs(p - q) for p, q in zip(x, y)))
    return most


def facts_of(facts):
    """A hash of what `info` says of the picture itself: the same on every system."""
    kept = {k: facts.get(k) for k in FACTS}
    return short(json.dumps(kept).encode())[:8] if facts else "-"


class One:
    """What the program makes of one fixture."""

    def __init__(self, program, folder, name, path):
        self.name = name
        raw = os.path.join(folder, name + ".raw")
        self.info, out, said = ask(program, "info", path, "--json")
        facts = json.loads(out) if out.startswith("{") else {}
        self.facts = facts_of({} if self.info else facts)
        self.exit, _, more = ask(program, "decode", path, "--raw", raw)
        self.told = out.strip()
        self.said = " ".join([said, more, facts.get("how") or ""]).strip()
        self.pixels = None
        if self.exit == 0:
            self.pixels = read(raw)
            self.said += json.loads(read(raw[:-4] + ".json"))["warning"] or ""
        kind = facts.get("kind") or (json.loads(read(path + ".expect.json"))["kind"] if name not in RAWS else "raw")
        self.kind = kind or "none"
        self.hash = short(self.pixels) if self.exit == 0 else "-"
        self.png = "-"      # the pixels of the PNG saved from it: "=" the same
        self.off = 0        # how many levels these are from its own at the most


def look(program, folder):
    """Every fixture opened, decoded, saved as PNG in one go and read back."""
    with concurrent.futures.ThreadPoolExecutor(min(8, os.cpu_count() or 1)) as pool:
        paths = files(folder)
        found = dict(zip(paths, pool.map(lambda n: One(program, folder, n, paths[n]), paths)))
        out = os.path.join(folder, "png")
        start = time.monotonic()
        _, text, _ = ask(program, "convert", FIXTURES, os.path.join(folder, "raws"), "--to", "png", "--out", out, "--json")
        seconds = time.monotonic() - start
        lines = [json.loads(line) for line in text.splitlines()]
        saved = {os.path.basename(line["in"]): line["out"] for line in lines if line["result"] == "saved"}

        def back(item):
            name, png = item
            code, _, said = ask(program, "decode", png, "--raw", png + ".raw")
            pixels = read(png + ".raw") if code == 0 else said.encode()
            if pixels == found[name].pixels:
                return name, "=", 0
            return name, short(pixels), largest(pixels, found[name].pixels or b"")
        for name, png, off in pool.map(back, saved.items()):
            found[name].png, found[name].off = png, off
    print(f"{len(found)} files; {len(saved)} saved as PNG in {seconds:.1f} s")
    return found


def record(program):
    with tempfile.TemporaryDirectory() as folder:
        found = look(program, folder).values()
    apart, index = b"", []
    for one in found:
        if one.exit == 0 and one.kind in LOSSY:
            rgb = os.path.join(FIXTURES, one.name + ".rgb")
            python = read(rgb) if os.path.exists(rgb) else b""
            if python != one.pixels:
                same = len(python) == len(one.pixels)
                index.append([one.name, len(one.pixels), same])
                apart += bytes((p - q) & 255 for p, q in zip(one.pixels, python)) if same else one.pixels
    with open(VALUES, "w", encoding="utf-8", newline="\n") as fh:
        fh.write("# dfv_app on Windows over the fixtures (native/ci/sweep.py record): the exit codes of `info` and `decode`, a\n"
                 "# quarter of the pixels' SHA-256, that of the PNG saved from them (=: the same), the kind, a hash of what\n"
                 "# `info` says of the picture (FACTS there), the file\n")
        fh.writelines(f"{o.info} {o.exit} {o.hash} {o.png} {o.kind} {o.facts} {o.name}\n" for o in found)
    with open(APART, "wb") as fh:
        fh.write(lzma.compress(json.dumps(index).encode() + b"\n" + apart, preset=9))
    print(f"{len(index)} apart from Python's, {os.path.getsize(APART):,} bytes")
    return 0


def made_for_arm(program):
    """Whether a Windows program is one for Arm: the machine in its header."""
    with open(program, "rb") as fh:
        head = fh.read(4096)
    at = int.from_bytes(head[0x3C:0x40], "little")
    return head[at:at + 6] == b"PE\0\0\x64\xaa"


def recorded():
    with open(VALUES, encoding="utf-8") as fh:
        return {parts[6]: parts[:6] for parts in (line.rstrip("\n").split(" ", 6) for line in fh if line[0] != "#")}


def windows_pixels(values):
    """A function: the pixels of a file on Windows, None when they aren't kept."""
    index, _, apart = lzma.decompress(read(APART)).partition(b"\n")
    parts, at = {}, 0
    for name, size, same in json.loads(index):
        parts[name] = (apart[at:at + size], same)
        at += size

    def of(name):
        part, same = parts.get(name, (None, True))
        rgb = os.path.join(FIXTURES, name + ".rgb")
        pixels = read(rgb) if same and os.path.exists(rgb) else part
        if part and same and pixels:
            pixels = bytes((p + q) & 255 for p, q in zip(pixels, part))
        return pixels if pixels is not None and short(pixels) == values[name][2] else None
    return of


def check_files(found, faults, news):
    values = recorded()
    pixels = windows_pixels(values)
    table = collections.defaultdict(lambda: {"open": 0, "same": 0, "largest": 0, "refused": 0, "not_yet": 0})
    for name, one in found.items():
        info, code, digest, png, kind, facts = values.get(name, ("1", "1", "-", "-", one.kind, "-"))
        row = table[kind]
        if sys.platform != "win32" and OF_WINDOWS.search(one.said):
            faults.append(f"{name}: words of Windows': {one.said}")
        why = BY_ITS_CODEC.get(name) or NOT_YET.get(kind)
        one.not_yet = bool(one.exit and why and why.search(one.said))
        if facts != "-" != one.facts != facts:
            faults.append(f"{name}: `info` says something else of the picture than on Windows: {one.told}")
        if one.not_yet:
            row["not_yet"] += 1
        elif one.exit == 0 and code != "0":
            row["open"] += 1
            news.append(name)
        elif [str(one.info), str(one.exit)] != [info, code]:
            faults.append(f"{name}: exit codes {one.info} and {one.exit}, on Windows {info} and {code}: {one.said}")
        elif one.exit:
            row["refused"] += 1
        else:
            row["open"] += 1
            most = 0
            if one.hash == digest:
                row["same"] += 1
            else:
                want = pixels(name)
                most = largest(one.pixels, want) if want is not None else 999
                if name in BY_THE_CPU and most < 999:
                    print(f"{name}: damaged, and up to {most} levels from Windows' pixels, as this processor makes other ones of it")
                    continue
                row["largest"] = max(row["largest"], most)
                if most > (WITHIN if kind in LOSSY else 0):
                    faults.append(f"{name} ({kind}): " + (f"{most} levels from Windows' pixels" if want is not None else
                                                          "other pixels than on Windows (whose aren't kept: how far apart isn't known)"))
            # (Where a lossy kind is shown a little otherwise, its PNG is another one too.)
            if one.png != png and not (kind in LOSSY and most and png != "="):
                if png != "=" and one.png == BY_INTELS_RCPPS.get(name):
                    print(f"{name}: saved as PNG {one.off} levels from what is shown, with the pixels that an Intel's rcpps makes")
                    continue
                if png != "=" and name in BY_FRECPE and one.png == BY_FRECPE[name]:
                    print(f"{name}: saved as PNG {one.off} levels from what is shown, with the pixels that Arm's FRECPE makes")
                    continue
                may, cause = SAVED_BY_THE_CPU.get(name, (0, None))
                if cause and png != "=" and one.off <= may:
                    print(f"{name}: saved as PNG {one.off} levels from what is shown, with other pixels than Windows' PNG: {cause}")
                    continue
                faults.append(f"{name}: saved as PNG it has pixels of its own ({one.png}, on Windows {png}; {one.off} levels from those shown)")
    return table


def check_formats(program, folder, faults):
    """{format: "exact", a mean difference, "written" or "not yet"}"""
    keys = re.findall(r"\w+", re.search(r"KEY is one of:\n(.*?)\n\n", ask(program, "--help")[1].replace("\r", ""), re.S).group(1))
    out = {}
    raw = os.path.join(folder, "back.raw")
    for key in keys:
        for more in ("", "--lossless"):
            marks, exact = [0.0], (key, more) in EXACT or (key, "") in EXACT
            for source in SOURCES:
                path = os.path.join(FIXTURES, source)
                # (A WBMP is known by its name alone; the others by what is in them.)
                made = os.path.join(folder, "made.wbmp" if key == "wbmp" else "made")
                code, _, said = ask(program, "convert", path, made, "--format", key, *more.split())
                if code == 3 and said.startswith("Not yet"):
                    marks = None
                    if key not in NOT_WRITTEN:
                        faults.append(f"{key} can't be written any more: {said.strip()}")
                    break
                if code == 2 and more and "can't be saved without loss" in said and not exact:
                    marks = []
                    break
                if code == 0:
                    code, _, said = ask(program, "info", made)
                if code or key not in NEAR and not exact:
                    if code and key != "pdf":  # (Written for others to read.)
                        faults.append(f"{source} as {key} {more}: {said.strip()}")
                    continue
                ask(program, "decode", path, "--raw", raw)
                was = read(raw)
                code, _, said = ask(program, "decode", made, "--raw", raw)
                now = read(raw) if code == 0 else b""
                marks.append(sum(abs(p - q) for p, q in zip(was, now)) / len(was) if len(was) == len(now) else 999)
            if marks is None:
                out[key] = "not yet"
                break
            if not marks:
                continue
            wrong = max(marks) > (0 if exact else NEAR.get(f"{key} {more}".strip(), NEAR.get(key, 0)))
            if wrong:
                faults.append(f"{key} {more}: {max(marks):.2f} levels from the picture that was saved, on average")
            out[f"{key} {more}".strip()] = "exact" if exact and not wrong else round(max(marks), 2) if key in NEAR or exact else "written"
    return out


def check(program, report):
    faults, news = [], []
    if sys.platform == "win32" and made_for_arm(program):
        BY_THE_CPU.add(ARMS_OWN)
        SAVED_BY_THE_CPU.update(ARMS_SAVED)
        BY_FRECPE.update(ARMS_FRECPE)
    with tempfile.TemporaryDirectory() as folder:
        found = look(program, folder)
        table = check_files(found, faults, news)
        formats = check_formats(program, folder, faults)
    print(f"\n{'kind':<10}{'open':>6}{'same pixels':>13}{'largest difference':>20}{'refused as on Windows':>23}{'not yet here':>14}")
    for kind, r in sorted(table.items()):
        print(f"{kind:<10}{r['open']:>6}{r['same']:>13}{r['largest']:>20}{r['refused']:>23}{r['not_yet']:>14}")
    print("\nSaved and read back (mean difference in levels): " + ", ".join(f"{k} {v}" for k, v in formats.items()))
    missing = sorted(set(recorded()) - set(found))
    if missing:
        print(f"Not on this machine: {', '.join(missing)}")
    if news:
        print(f"::warning::open here, but refused when the values were recorded (sweep.py record again): {', '.join(news)}")
    for fault in faults:
        print("::error::" + fault.replace("\n", " "))
    if report:
        os.makedirs(os.path.dirname(os.path.abspath(report)), exist_ok=True)
        with open(report, "w", encoding="utf-8") as fh:
            json.dump({"kinds": table, "formats": formats, "missing": missing, "faults": faults,
                       "not_yet": sorted(n for n, o in found.items() if o.not_yet)}, fh, indent=0)
    return 1 if faults or not found else 0


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("what", choices=("check", "record"))
    parser.add_argument("program")
    parser.add_argument("--report")
    a = parser.parse_args()
    program = os.path.abspath(a.program)
    return record(program) if a.what == "record" else check(program, a.report)


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    sys.exit(main())
