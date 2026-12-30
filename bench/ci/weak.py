"""DFV against the other programs, everybody held to 2 processor cores and 2 GB (P6-R5w, docs/PHASE6_DESIGN.md 7.3): one command, no window.

    python bench/ci/weak.py --app dfv_app --bench engine_bench --out weak.json [--name windows] [--rounds 3] [--minutes 20]
        [--heic FILE --heic-truth JPEG]   where nothing here writes a HEIC: one that is there, and the picture it was made from
        [--raw FILE]                      a camera's file that holds a JPEG of the whole picture, for the RAW rows
        [--lock FOLDER]                   made before each round of a row and removed after it, so that no two agents time at once
        [--large 100,600t]                the large pictures, in megapixels: a JPEG each, with t a TIFF too; 0: none
        [--rows "^600 MP"]                only the rows whose name has this in it (a regular expression)
        [--size 1500x1000 --many 8]       smaller, to try it

Pictures, tools, turns and checks are speed.py's (beside this). Windows: bench/smallpc.py's profile `small2`, a job of 2 GiB of committed
memory on two physical cores. Linux: `systemd-run --scope` with 2 GB and no swap, and `taskset`; if no scope can be had, the cores alone, and it says so.
DFV also gets DFV_SIM_RAM_MB and DFV_SIM_CPU=sse41: the others keep AVX2, for they have no such switch.
Opening: time inside the process, the file read once before, to all pixels in memory. Converting: start to exit; libvips, where it has no program
of its own, by its own clock inside Python, without Python's start. Every result is checked once (kind, size, pixels; an opening's pixels too) before its time counts.
Memory: the most a program had in any round, a library's with Python's own 10 to 50 MB. Windows: committed, which is all that the job limits, and beside it in memory, mapped files too:
a program that maps a large file has more than 2 GB, and where DFV says it did ("road":"scratch") the row says so. Linux: resident, mapped files too.
Who fails is told with the reason. Exit code 1 only when DFV failed (not: refused in words to hold a picture whole) or gave a wrong one where another program managed it, or none was there to try.
"""
import argparse
import contextlib
import glob
import importlib.util
import io
import json
import os
import platform
import re
import shutil
import stat
import statistics
import subprocess
import sys
import tempfile
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path[:0] = [HERE, os.path.dirname(HERE)]
import speed  # noqa: E402
from speed import WINDOWS, path  # noqa: E402

GB, LONGEST = 2**30, 150        # (seconds: whoever takes longer for one picture has failed)
AHEAD = 1.15
SIM = {"DFV_SIM_RAM_MB": "4096", "DFV_SIM_CPU": "sse41"}        # smallpc.py's; there it says why
LAST = {}                       # what `held` saw of the last program: its peak, its CPU seconds, what it said
CANNOT_SHOW = "a slow processor's single thread, a hard disk's cold start, a slow memory bus; the files are in the system's cache"


# -- holding a program ------------------------------------------------------------------------------------------------

def two_cores():
    """Two processors of different cores that this process may use (Linux)."""
    seen, out = set(), []
    for c in sorted(os.sched_getaffinity(0)):
        try:
            with open(f"/sys/devices/system/cpu/cpu{c}/topology/thread_siblings_list") as f:
                core = f.read().strip()
        except OSError:
            core = c
        if core not in seen:
            seen.add(core)
            out.append(c)
    return (out + sorted(os.sched_getaffinity(0) - set(out)))[:2]


def scope():
    """(what starts a program with 2 GB and two cores on Linux, in words)"""
    cores = ["taskset", "-c", ",".join(map(str, two_cores()))]
    limits = ["--scope", "-q", "-p", "MemoryMax=2G", "-p", "MemorySwapMax=0", "-p", "OOMPolicy=continue"]
    ways = [["systemd-run", "--user", *limits], ["sudo", "-n", "--preserve-env", "systemd-run", f"--uid={os.getuid()}", f"--gid={os.getgid()}", *limits]]
    for way in ways:
        # (That it starts is not enough: this Python has to run in it, and the group it is in has to have the limit.)
        ask = "print(open('/sys/fs/cgroup' + open('/proc/self/cgroup').read().split(':')[-1].strip() + '/memory.max').read())"
        _, wrong, said = speed.call([*way, *cores, sys.executable, "-c", ask], 20)
        if not wrong and said.split()[-1:] == [str(2 * GB)]:
            return way + cores, f"cores {cores[2]}, 2 GB and no swap by {' '.join(way[:2])}"
    return cores, f"cores {cores[2]} ALONE, no limit on memory: systemd-run gives none here"


def inside(facts, limit, *command):
    """Within the limits: starts the program, and says how long it took and the most memory it had. (So nobody pays for systemd-run's start.)"""
    import resource
    late = threading.Event()

    def stop(p):
        late.set()
        p.kill()
    t = time.perf_counter()
    try:
        with subprocess.Popen(command) as p:
            clock = threading.Timer(float(limit), stop, [p])
            clock.daemon = True
            clock.start()
            # (Not wait(timeout): on Linux that looks only every 50 ms, and so every time was a step of 50.)
            code = p.wait()
            ms = (time.perf_counter() - t) * 1000
            clock.cancel()
        code = f"stopped after {limit} s" if late.is_set() else code
    except OSError as e:
        ms, code = (time.perf_counter() - t) * 1000, str(e)
    used = resource.getrusage(resource.RUSAGE_CHILDREN)
    with open(facts, "w") as f:
        json.dump(dict(ms=ms, code=code, peak=used.ru_maxrss * 1024, cpu=used.ru_utime + used.ru_stime), f)


class Limits:
    def __init__(self):
        if WINDOWS:
            import ctypes
            import smallpc
            # (Handed on to every program started here: a crash ends it, and no box asks about it.)
            ctypes.windll.kernel32.SetErrorMode(0x1 | 0x2 | 0x8000)
            self.pc = smallpc.Profile("small2")
            self.env, self.said = self.pc.dfv_env(), f"a job of 2 GiB committed; {self.pc.why}"
            self.cannot = "; ".join((CANNOT_SHOW, *smallpc.NOT_COUNTED))
        else:
            self.way, self.said = scope()
            # (Its names are of x86-64's instructions.)
            self.env = {k: v for k, v in SIM.items() if k != "DFV_SIM_CPU" or platform.machine() == "x86_64"}
            self.cannot = CANNOT_SHOW + "; memory is what was resident, mapped files too, of a program's largest process"
        # (numpy, with which the libraries' pixels are checked, sets 800 MB aside for its threads otherwise.)
        self.env = {**os.environ, **self.env, "OPENBLAS_NUM_THREADS": "1"}

    def __call__(self, command, limit=LONGEST):
        """speed.call, within the limits."""
        LAST.clear()
        try:
            ms, code, said = (self.windows if WINDOWS else self.linux)(command, limit)
        except OSError as e:
            return 0, str(e), ""
        LAST["said"] = said = said.decode("utf-8", "replace").strip()
        if code in (-9, 137):
            code = "killed, its 2 GB were full"
        return ms, None if code == 0 else f"{code if isinstance(code, str) else f'exit code {code}'}: {words(said)}", said

    def windows(self, command, limit):
        import smallpc
        t = time.perf_counter()
        p, job = smallpc.popen(command, self.pc, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=self.env, creationflags=subprocess.CREATE_NO_WINDOW)
        done, seen, resident = threading.Event(), [], Resident(p, job)
        if isinstance(command, str):        # (IrfanView: the one here that has windows at all.)
            threading.Thread(target=no_window, args=(p, done, seen), daemon=True).start()
        try:
            out, err = p.communicate(timeout=limit)
            ms, code = (time.perf_counter() - t) * 1000, "it opened a window, and was ended" if seen else p.returncode
        except subprocess.TimeoutExpired:
            p.kill()
            out, err = p.communicate()
            ms, code = 0, f"stopped after {limit} s"
        finally:
            done.set()
            there, r = resident.end(), job.record()
            job.close()
        LAST.update(peak=r["job_peak_commit"], resident=there, cpu=r["job_cpu"])
        return ms, code, out + b"\n" + err

    def linux(self, command, limit):
        with tempfile.TemporaryDirectory() as folder:
            facts = path(folder, "facts")
            r = subprocess.run([*self.way, sys.executable, os.path.abspath(__file__), "inside", facts, str(limit), *command], stdin=subprocess.DEVNULL, capture_output=True,
                               env=self.env, timeout=limit + 60)
            if not os.path.exists(facts):       # (The scope was ended with everything in it.)
                return 0, r.returncode if r.returncode else "no word of it", r.stdout + b"\n" + r.stderr
            with open(facts) as f:
                it = json.load(f)
        LAST.update(peak=it["peak"], cpu=it["cpu"])
        return it["ms"], it["code"], r.stdout + b"\n" + r.stderr


class Resident:
    """The most that the largest process of a job on Windows had in memory, its mapped files too: what the job's limit doesn't count. The first process is known by its handle;
    those it starts (Python's own, behind a virtual environment's python.exe) are looked for every 20 ms."""
    def __init__(self, first, job):
        import ctypes
        from ctypes import wintypes as W

        class List(ctypes.Structure):
            _fields_ = [("assigned", W.DWORD), ("n", W.DWORD), ("ids", ctypes.c_size_t * 64)]

        class Counters(ctypes.Structure):
            _fields_ = [("cb", W.DWORD), ("faults", W.DWORD)] + [(n, ctypes.c_size_t) for n in ("peak", "now", "a", "b", "c", "d", "pagefile", "peak_pagefile")]
        self.k, self.List, self.Counters, self.byref, self.sizeof = ctypes.WinDLL("kernel32"), List, Counters, ctypes.byref, ctypes.sizeof
        self.k.OpenProcess.restype = W.HANDLE
        self.k.CloseHandle.argtypes = [W.HANDLE]
        self.k.K32GetProcessMemoryInfo.argtypes = [W.HANDLE, ctypes.c_void_p, W.DWORD]
        self.k.QueryInformationJobObject.argtypes = [W.HANDLE, ctypes.c_int, ctypes.c_void_p, W.DWORD, ctypes.c_void_p]
        self.first, self.job, self.seen, self.done = first, job, {}, threading.Event()
        self.thread = threading.Thread(target=self.look, daemon=True)
        self.thread.start()

    def look(self):
        while not self.done.wait(0.02):
            now = self.List()
            self.k.QueryInformationJobObject(self.job.handle, 3, self.byref(now), self.sizeof(now), None)        # 3: JobObjectBasicProcessIdList
            for pid in now.ids[:now.n]:
                if pid != self.first.pid and pid not in self.seen:
                    self.seen[pid] = self.k.OpenProcess(0x1000, False, pid)      # PROCESS_QUERY_LIMITED_INFORMATION: a process that has ended still says its peak

    def end(self):
        """(Before the job is closed.)"""
        self.done.set()
        self.thread.join()
        most, those = 0, [h for h in self.seen.values() if h]
        for h in [int(self.first._handle), *those]:
            it = self.Counters()
            it.cb = self.sizeof(it)
            if self.k.K32GetProcessMemoryInfo(h, self.byref(it), self.sizeof(it)):
                most = max(most, it.peak)
        for h in those:
            self.k.CloseHandle(h)
        return most


def words(said):
    """Of all a program said, the line that says what was wrong."""
    lines = [line.strip() for line in said.splitlines() if line.strip()]
    said = next((line for line in lines if "Unhandled Exception" in line), lines[-1] if lines else "it said nothing")
    return said[:500]


def no_window(p, done, seen):
    """Ends `p` as soon as it has a window that can be seen."""
    import ctypes
    from ctypes import wintypes as W
    user = ctypes.WinDLL("user32")
    kind = ctypes.WINFUNCTYPE(W.BOOL, W.HWND, W.LPARAM)

    def look(window, _):
        pid = W.DWORD()
        user.GetWindowThreadProcessId(window, ctypes.byref(pid))
        if pid.value == p.pid and user.IsWindowVisible(window):
            user.ShowWindowAsync(window, 0)
            seen.append(window)
        return True
    look = kind(look)
    while not done.wait(0.02):
        user.EnumWindows(look, 0)
        if seen:
            return p.kill()


class Part(speed.Part):
    """speed.py's, and what it took of memory and what it said."""
    peak, resident, said = 0, 0, ""

    @property
    def scratch(self):
        """Whether DFV says that it had the whole picture in a temporary file: mapped, so no limit on committed memory counts it."""
        return '"road":"scratch"' in self.said

    def run(self, counted):
        if not (self.failed or self.absent):
            LAST.clear()
            super().run(counted)
            self.peak, self.resident = (max(getattr(self, n), LAST.get(n) or 0) for n in ("peak", "resident"))
            self.said = LAST.get("said", "")


# -- the pictures -----------------------------------------------------------------------------------------------------

def truths(work, im):
    """What speed.py compares with, of the picture `im`."""
    import numpy as np
    from PIL import Image
    np.save(path(work, "truth.npy"), np.asarray(im)[8::16, 8::16])
    im.resize((375, 250), Image.Resampling.BOX).save(path(work, "truth.png"))


def tiled(work, small, size, kinds):
    """A large picture, made of `small` side by side."""
    import numpy as np
    from PIL import Image
    os.makedirs(work)
    pixels = np.asarray(small)
    im = Image.fromarray(np.tile(pixels, (-(-size[1] // pixels.shape[0]), -(-size[0] // pixels.shape[1]), 1))[:size[1], :size[0]])
    truths(work, im)
    for name, how in (("photo.jpg", dict(quality=92, subsampling=2)), ("photo.tif", dict(compression="tiff_lzw", tiffinfo={317: 2}))):
        if name in kinds:
            im.save(path(work, name), **how)


def camera_jpeg(file):
    """The largest JPEG in a camera's file, as a picture."""
    from PIL import Image
    with open(file, "rb") as f:
        data = f.read()
    best = None
    for m in re.finditer(b"\xff\xd8\xff", data):
        with contextlib.suppress(Exception):
            im = Image.open(io.BytesIO(data[m.start():]))
            if im.format in ("JPEG", "MPO") and (best is None or im.size > best.size):
                im.load()
                best = im
    return best.convert("RGB")


class Developed:
    """Whether a RAW's result is that photo: a JPEG as large as the sensor's picture or the camera's own (each program cuts the edges a little differently), and as light and
    dark in the same places. The colours are each program's own."""
    many = 0

    def __init__(self, truth):
        from PIL import Image
        self.size, self.small = truth.size, truth.convert("L").resize((96, 64), Image.Resampling.BOX)

    def like(self, im):
        import numpy as np
        from PIL import Image
        assert all(abs(a / b - 1) < 0.02 for a, b in zip(im.size, self.size)), f"{im.size}, not about {self.size}"
        same = float(np.corrcoef(np.asarray(im.convert("L").resize((96, 64), Image.Resampling.BOX)).ravel(), np.asarray(self.small).ravel())[0, 1])
        assert same > 0.85, f"not the same picture: {same:.2f} alike"

    def __call__(self, out, before):
        from PIL import Image
        assert speed.good(out), "it wrote nothing"
        said = f"{os.path.getsize(out) / 1e6:.1f} MB"
        if before:
            assert before == said, f"{said}, and before it was {before}"
            return before
        with Image.open(out) as im:
            assert im.format == "JPEG", im.format
            self.like(im)
        return said


# -- the programs this PC has, beside speed.py's ----------------------------------------------------------------------

def vips_main(source, out, options, size):
    """libvips where there is no `vips` program: its time from opening to the written file."""
    import pyvips
    t = time.perf_counter()
    im = pyvips.Image.thumbnail(source, int(size.split("x")[0])) if size != "-" else pyvips.Image.new_from_file(source, access="sequential")
    im.write_to_file(out + options)
    print(json.dumps({"ms": (time.perf_counter() - t) * 1000}))


CODECS = {"photo.jpg": ("libjpeg-turbo", "jpeg8"), "photo.png": ("libpng", "png"), "photo.webp": ("libwebp", "webp"), "photo.jxl": ("libjxl", "jpegxl")}


def codec_main(name, truth, file):
    """The plain library that Python's imagecodecs holds, where speed.py finds none: from the file's name to the pixels, the second time."""
    import imagecodecs
    how = {"numthreads": 2} if name == "jpegxl" else {}
    for _ in range(2):
        out = None
        t = time.perf_counter()
        with open(file, "rb") as f:
            out = getattr(imagecodecs, name + "_decode")(f.read(), **how)
        took = (time.perf_counter() - t) * 1000
    import numpy as np
    print(json.dumps({"ms": took, "size": [out.shape[1], out.shape[0]], "off": speed.off(np.load(truth), out[8::16, 8::16])}))


def opened(size):
    """Reads what `codec_main` says."""
    def read(said):
        facts = json.loads(next(line for line in said.splitlines() if line.startswith("{")))
        assert facts["size"] == list(size) and facts["off"] < 8, facts
        return {"whole": facts["ms"]}
    return read


def own_clock(said):
    return {"ms": json.loads(next(line for line in said.splitlines() if line.startswith("{")))["ms"]}


def programs(work):
    """What stands beside the repository in dfv-bench-data on the PC this is written on (nothing of it on a runner): {name: file}."""
    import paths
    found = {"IrfanView": path(paths.VIEWERS, "irfanview", "app", "i_view64.exe"), "NConvert": path(paths.VIEWERS, "nconvert", "app", "NConvert", "nconvert.exe"),
             "wic_convert": path(paths.TOOLS, "wic_convert.exe")}
    ini = path(work, "irfan")
    os.makedirs(ini)
    with open(path(ini, "i_view64.ini"), "w") as f:     # (As bench/export_bench.py has them; JPEG with 4:2:0.)
        f.write("[JPEG]\nSave Quality=90\nNoSampling=0\nSave Progressive=0\nKeepQuality=0\nSetSize=0\n[PNG]\nCompressionLevel=7\nSaveInterlaced=0\nPngOptim=0\n"
                "[WEBP]\nSaveQuality=92\nMethod=2\nSaveOption=0\n")
    return {n: f for n, f in found.items() if os.path.exists(f)}


def others(there, work):
    """For speed.conversions: IrfanView, NConvert, Windows' codecs by a program of a few KB (quicker to start than .NET's), and libvips from Python."""
    def ask(source, to, half):
        folder, ways = os.path.isdir(source), []
        q = "80" if folder else "90"
        files = sorted(glob.glob(path(source, "*.jpg"))) if folder else [source]
        if "IrfanView" in there:
            resize = f" /resize=({half[0]},{half[1]}) /resample" if half else ""
            ways.append(("IrfanView", there["IrfanView"], lambda out: f'"{there["IrfanView"]}" "{path(source, "*.jpg") if folder else source}"{resize} /convert="{path(out, "*.jpg") if folder else out}"'
                         f' /silent /ini="{path(work, "irfan")}\\"' + (f" /jpgq={q}" if to == "jpg" else "")))
        if "NConvert" in there:
            how = {"jpg": ["-out", "jpeg", "-q", q, "-subsampling", "0"], "png": ["-out", "png", "-clevel", "7"], "webp": ["-out", "webp", "-q", "92"]}[to]
            size = ["-rtype", "lanczos", "-resize", *map(str, half)] if half else []
            ways.append(("NConvert", there["NConvert"], lambda out: [there["NConvert"], "-quiet", "-overwrite", *how, *size, "-o", path(out, "%.jpg") if folder else out, *files]))
        if "wic_convert" in there and to != "webp" and not folder and not half:
            ways.append(("Windows' codecs, called from C++", there["wic_convert"], lambda out: [there["wic_convert"], source, out, *(["jpeg", "90", "420"] if to == "jpg" else ["png", "90"])]))
        if WINDOWS and not folder and not shutil.which("vips"):
            options = {"jpg": "[Q=90,subsample-mode=on]", "png": "[compression=7,filter=all]", "webp": "[Q=92,effort=2]"}[to]
            ways.append(("libvips, its own clock", sys.executable, lambda out: [sys.executable, os.path.abspath(__file__), "vips", source, out, options, f"{half[0]}x{half[1]}" if half else "-"], own_clock))
        return ways
    return ask


# -- the rows ---------------------------------------------------------------------------------------------------------

def dumped(a, file):
    """DFV's own pixels of `file`, once: engine_bench says only how long it took."""
    import numpy as np
    raw = path(os.path.dirname(file), "dump.raw")
    _, wrong, said = speed.call([a.bench, "--warmup", "0", "--runs", "1", "--dump", raw, file])
    facts = json.loads(next((line for line in said.splitlines() if line.startswith("{")), "{}"))
    if wrong or facts.get("error") or not speed.good(raw):
        raise ValueError(facts.get("error") or wrong or "no pixels")
    try:
        return np.fromfile(raw, np.uint8).reshape(facts["height"], facts["width"], 3)
    finally:
        os.remove(raw)


def proved(a, part, file, right):
    """Fails DFV's opening of `file` unless `right` is content with its pixels."""
    try:
        right(dumped(a, file))
        print(f"DFV's pixels of '{part.row}' are right")
    except Exception as e:
        part.failed = str(e)
        print(f"FAILED DFV in '{part.row}': {reason(part.failed)}")


def rows_of(a, work, size, names, wic, more, to_jpeg, rows=(), lacks=None, small=None, before=""):
    """speed.py's openings of `names` and its conversions, those in `rows` and of `to_jpeg`."""
    lacks = lacks or {}
    parts = [p for p in speed.openings(a, work, size, lacks, *wic, names=names) if "whole" in p.columns]
    def right(pixels):
        import numpy as np
        far = speed.off(np.load(path(work, "truth.npy")), pixels[8::16, 8::16])
        assert pixels.shape[:2] == size[::-1] and far < 8, f"DFV opens it wrongly: {far:.1f} off"
    for p in parts:
        p.columns = ("whole",)
        if p.who == "DFV":
            proved(a, p, p.command[-1], right)
    if WINDOWS and importlib.util.find_spec("imagecodecs"):
        ours = {who for who, _ in CODECS.values()}
        parts = [p for p in parts if p.who not in ours]
        for name in names:
            if name in CODECS and name not in lacks:
                who, codec = CODECS[name]
                parts.append(Part("open " + name, who, [sys.executable, os.path.abspath(__file__), "codec", codec, path(work, "truth.npy"), path(work, name)], opened(size), columns=("whole",)))
    wanted = [*rows, *(f"{n} to JPEG" for n, _ in to_jpeg)]
    parts += speed.conversions(a, work, size, small, a.many, lacks, *wic, to_jpeg=to_jpeg, rows=wanted, others=more)
    if WINDOWS and any("C++" in p.who for p in parts):      # (Its row has the quicker way of asking Windows.)
        quick = {p.row for p in parts if "C++" in p.who}
        parts = [p for p in parts if not (p.who == "Windows' codecs" and p.row in quick)]
    for p in parts:
        p.row = before + p.row
        if p.who == "DFV" and p.out and not p.check.many:
            p.command = [*p.command, "--trace"]
    return parts


def raw_rows(a, work, wic, more):
    from PIL import Image
    truth = camera_jpeg(a.raw)
    check, file = Developed(truth), path(work, "photo" + os.path.splitext(a.raw)[1])
    shutil.copy(a.raw, file)

    def opened(said):
        facts = json.loads(next(line for line in said.splitlines() if line.startswith("{")))
        w, h = facts["size"] if isinstance(facts["size"], list) else (facts["width"], facts["height"])
        assert not facts.get("error") and all(abs(x / y - 1) < 0.02 for x, y in zip((w, h), check.size)), f"{w}x{h}: {facts.get('error')}"
        return {"whole": facts.get("median_total_ms", facts.get("ms"))}
    kind, parts = os.path.splitext(a.raw)[1][1:].upper(), []
    row = f"open a RAW ({kind}), developed"
    parts.append(Part(row, "DFV", [a.bench, "--runs", "1", file], opened, columns=("whole",)))
    proved(a, parts[0], file, lambda pixels: check.like(Image.fromarray(pixels)))
    if WINDOWS:
        parts.append(Part(row, "Windows' codecs", wic[0] and [wic[0], "decode", "whole", "-", file], opened, columns=("whole",), doubt=wic[1]))
    im = "magick" if shutil.which("magick") else "convert"
    ways = [(w, p, c, *r) for w, p, c, *r in more(file, "jpg", None)] + ([] if WINDOWS else [
        ("ImageMagick", im, lambda out: [im, file, "-quality", "90", "-sampling-factor", "4:2:0", out]), ("vips", "vips", lambda out: ["vips", "copy", file, out + "[Q=90,subsample-mode=on]"])])
    # IrfanView saves the camera's own JPEG: against that DFV is asked for the same.
    for row, options, who in ((f"RAW ({kind}) to JPEG, developed", [], lambda w: w != "IrfanView"), (f"RAW ({kind}) to JPEG, from the camera's own JPEG", ["--raw", "preview"], lambda w: w == "IrfanView")):
        mine = [("DFV", a.app, lambda out: [a.app, "convert", file, out, "--quality", "90", "--subsampling", "420", *options, "--trace"])]
        for name, program, command, *read in mine + [w for w in ways if who(w[0])]:
            out = path(work, "raw-" + re.sub("[^a-zA-Z]", "", row[-9:] + name) + ".jpg")
            parts.append(Part(row, name, command(out) if shutil.which(program) else None, *read, out=out, check=check))
    return parts


def keep(work, writable=False):
    """The pictures can't be changed while everybody reads them. (NConvert, asked wrongly, once saved its result over the source.)"""
    for file in glob.glob(path(work, "**", "*.*"), recursive=True):
        if os.path.isfile(file) and re.match(r"photo|p\d+\.jpg", os.path.basename(file)):
            os.chmod(file, stat.S_IREAD | (stat.S_IWRITE if writable else 0))


@contextlib.contextmanager
def lock(folder):
    """The folder that says "somebody is timing": only one made here is removed here."""
    for i in range(720 if folder else 0):
        try:
            os.mkdir(folder)
            break
        except FileExistsError:
            if i % 12 == 0:
                print(f"waiting for {folder}", flush=True)
            time.sleep(5)
    else:
        if folder:
            raise SystemExit(f"{folder} is still there after an hour")
    try:
        yield
    finally:
        if folder:
            os.rmdir(folder)


def take_turns(parts, rounds, deadline, folder):
    """Row by row, each round in the opposite order of the last; round 0 checks and isn't counted. What the time doesn't reach is named."""
    for row in dict.fromkeys(p.row for p in parts):
        here = [p for p in parts if p.row == row]
        if time.monotonic() > deadline:
            print(f"LEFT OUT '{row}': the time is up")
            for p in here:
                p.absent = True
            continue
        begun = time.monotonic()
        for i in range(rounds + 1):
            with lock(folder):
                for p in here[::-1 if i % 2 else 1]:
                    p.run(i > 0)
        print(f"'{row}' took {time.monotonic() - begun:.0f} s", flush=True)


WHOLE = "to be read whole"      # (engine_bench's words when a picture is too big for that. The window then shows a smaller copy, which nothing here times.)


def reason(failed):
    """Why somebody failed, in few words."""
    failed = " ".join(failed.split())
    if WHOLE in failed:
        return "refused in words: too big for the memory there is, " + failed[failed.index("needs about"):].split(". ")[0]
    if re.search("VipsForeignLoad|not a known file format|No imaging component|0x88982F8B|has not been built in", failed):
        return "it can't read the format"
    if re.search(r"bad_alloc|not enough (memory|space|storage)|out of memory|OutOfMemory|cannot allocate|0x8007000E|insufficient memory|[Mm]emory (could|allocation)|1455|too little memory", failed):
        return "no memory: " + failed[:110]
    return failed[:140]


def table(parts):
    """A row for each job: DFV, the others with the fastest first, the ratio to that one, who failed and why."""
    rows = []
    for row in dict.fromkeys(p.row for p in parts):
        here = [p for p in parts if p.row == row and not p.absent]
        column = "ms" if any(p.out for p in here) else "whole"
        facts = {p.who: dict(times=[round(t, 1) for t in p.times.get(column, [])] if not p.failed else [], peak_mb=round(p.peak / 1e6), resident_mb=round(p.resident / 1e6) or None, scratch=p.scratch, failed=p.failed and reason(p.failed),
                             doubt=p.doubt, result=p.result) for p in here}
        mine = facts.pop("DFV", None)
        if mine is None:
            continue
        order = sorted((w for w in facts if facts[w]["times"]), key=lambda w: statistics.median(facts[w]["times"]))
        order += [w for w in facts if w not in order]
        best = order[0] if order and facts[order[0]]["times"] else None
        ratio = round(statistics.median(facts[best]["times"]) / statistics.median(mine["times"]), 2) if best and mine["times"] else None
        rows.append(dict(row=row, dfv=mine, others={w: facts[w] for w in order}, best=best, ratio=ratio, verdict=verdict(mine, best and facts[best], ratio)))
    return rows


def verdict(mine, best, ratio):
    if not mine["times"]:
        return "DFV refuses" if (mine["failed"] or "").startswith("refused") else "DFV FAILS" if mine["failed"] else "-"
    if not best:
        return "DFV alone"
    if ratio >= AHEAD and max(mine["times"]) < statistics.median(best["times"]):
        return "ahead"
    return "behind" if ratio < 1 else "less than 15% ahead" if ratio < AHEAD else "ahead, but not in every round"


def memory(f):
    """The most it had committed, which is what is limited on Windows, and the most it had in memory. (On Linux the limit is on the latter, and it is the only number.)"""
    if not f["resident_mb"]:
        return f"{f['peak_mb']} MB"
    return f"{f['peak_mb']} MB committed, {f['resident_mb']} in memory" + (" (the picture in a temporary file, which the limit doesn't count)" if f["scratch"] else "")


def cell(who, f):
    if f["failed"]:
        return f"{who} fails ({f['failed']}; {memory(f)})"
    t = f["times"]
    return (f"{who} {statistics.median(t):.0f} ms ({min(t):.0f}-{max(t):.0f})" if t else f"{who} -") + f", {memory(f)}" + (f", {f['doubt']}" if f["doubt"] else "")


def tell(rows, title):
    lines = [(r["row"], cell("DFV", r["dfv"]), "; ".join(cell(w, f) for w, f in r["others"].items()) or "nobody", f"{r['ratio']}x" if r["ratio"] else "-", r["verdict"]) for r in rows]
    for line in lines:
        print("ROW " + " | ".join(line))
    speed.summary(title, ("row", "DFV, and its most memory", "the others, the fastest first", "ratio", ""), lines)


def versions(there, more):
    """{tool: its version}"""
    out = {}
    if there:
        for name, file in there.items():
            if name == "wic_convert":
                continue        # (bench/tools/wic_convert.cpp; the codecs are Windows'.)
            said = speed.call(["powershell", "-NoProfile", "-Command", f"(Get-Item '{file}').VersionInfo.FileVersion"])[2]
            if name == "NConvert":
                said = (re.findall(r"(?i)NConvert v([\d.]+)", speed.call([file, "-help"])[2]) or [said])[0]
            out[name] = said.strip() or "?"
    if WINDOWS:
        out["Windows"] = platform.version()
        with contextlib.suppress(Exception):
            import pyvips
            out["libvips"] = ".".join(str(pyvips.version(i)) for i in range(3))
        with contextlib.suppress(ImportError):
            import imagecodecs
            out["the plain libraries"] = ", ".join(v for v in imagecodecs.version().split(", ") if v.startswith(("libjpeg_turbo", "libpng-", "libwebp", "libjxl")))
    for tool, *ask in (("magick", "-version"), ("convert", "-version"), ("vips", "--version"), ("cwebp", "-version"), ("dwebp", "-version"), ("heif-convert", "--version")):
        if shutil.which(tool) and not (WINDOWS and tool == "convert"):
            out[tool] = (speed.call([tool, *ask])[2].splitlines() or ["?"])[0]
    out["DFV"] = speed.call([more.app, "--version"])[2]
    return out


def main(argv):
    if argv[:1] == ["inside"]:
        return inside(*argv[1:])
    if argv[:1] == ["codec"]:
        return codec_main(*argv[1:])
    if argv[:1] == ["vips"]:
        return vips_main(*argv[1:])
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    for flag in ("--app", "--bench", "--out"):
        ap.add_argument(flag, required=True)
    for flag, default in (("--name", platform.system()), ("--work", "weak-work"), ("--libs", ""), ("--size", "6000x4000"), ("--many", 40), ("--rounds", 3), ("--minutes", 20), ("--heic", ""),
                          ("--heic-truth", ""), ("--raw", ""), ("--lock", ""), ("--rows", ""), ("--large", "100,600t")):
        ap.add_argument(flag, default=default, type=type(default))
    a = ap.parse_args(argv)
    if sys.platform not in ("win32", "linux"):
        raise SystemExit("no way to hold a program to 2 GB on this system")
    sys.stdout.reconfigure(errors="replace")
    begun = time.monotonic()
    a.app, a.bench, work = os.path.abspath(a.app), os.path.abspath(a.bench), os.path.abspath(a.work)
    for program in (a.app, a.bench):
        if not shutil.which(program):
            raise SystemExit(f"no program {program}")
    os.environ["DFV_SPEED_LIBS"] = a.libs and os.path.abspath(a.libs)
    from PIL import Image
    Image.MAX_IMAGE_PIXELS = None
    os.makedirs(work)       # (A new one: nothing of an earlier run is measured.)
    try:
        return measure(a, work, begun, Image)
    finally:
        keep(work, writable=True)
        shutil.rmtree(work, ignore_errors=True)


def measure(a, work, begun, Image):
    deadline = begun + a.minutes * 60
    size = w, h = tuple(map(int, a.size.split("x")))
    # Made and asked without limits; from `speed.call = held` on, everybody has them.
    lacks, small = speed.make(work, w, h, a.many)
    _, wrong, _ = speed.call([a.app, "convert", path(work, "photo.png"), path(work, "photo.jxl"), "--quality", "90"])
    if wrong:
        lacks["photo.jxl"] = wrong
    there = programs(work) if WINDOWS else {}
    tools = versions(there, a)
    wic = speed.build_wic(work) if WINDOWS else (None, None)
    more, held = others(there, work), Limits()
    print(f"{a.name}: {platform.platform()}, {platform.machine()}; held to {held.said}\nCANNOT SHOW: {held.cannot}")
    print(*(f"TOOL {t}: {v}" for t, v in tools.items()), sep="\n")
    speed.call, speed.Part = held, Part
    kinds = [("PNG", "photo.png"), ("WebP", "photo.webp"), ("AVIF", "photo.avif"), ("TIFF", "photo.tif"), ("JPEG XL", "photo.jxl")]
    heic = ("HEIC", "photo.heic")
    if "photo.heic" in lacks and a.heic:
        lacks.pop("photo.heic")
        heic = None
    elif "photo.heic" not in lacks:
        kinds.append(heic)
    parts = rows_of(a, work, size, ["photo.jpg", *(f for _, f in kinds)], wic, more, kinds,
                    ["JPEG to PNG", "JPEG to WebP", "JPEG to JPEG at half size", f"folder of {a.many} JPEGs to JPEG"], lacks, small)
    if heic is None:
        folder = path(work, "heic")
        os.makedirs(folder)
        shutil.copy(a.heic, path(folder, "photo.heic"))
        with Image.open(a.heic_truth) as im:
            truths(folder, im.convert("RGB"))
            parts += rows_of(a, folder, im.size, ["photo.heic"], wic, more, [("HEIC", "photo.heic")])
    if a.raw:
        parts += raw_rows(a, work, wic, more)
    elif "photo.heic" in lacks:
        print(f"LEFT OUT photo.heic: {lacks['photo.heic']}")
    if not a.raw:
        print("LEFT OUT the RAW rows: no camera's file was given")
    parts = [p for p in parts if re.search(a.rows, p.row)]
    keep(work)
    take_turns(parts, a.rounds, deadline, a.lock)
    # The large ones, one after the other, as each takes 1 to 2 GB on the disk. (With as many rounds: one alone was off by a quarter.)
    base = Image.open(path(work, "photo.png")).convert("RGB")
    for large in filter(lambda x: x.strip("t0"), a.large.split(",")):
        times, names = (float(large.strip("t")) * 1e6 / (w * h)) ** 0.5, ["photo.jpg"] + ["photo.tif"] * large.endswith("t")
        big = tuple(round(x * times / 16) * 16 for x in size)
        before, folder = f"{big[0] * big[1] / 1e6:.0f} MP: ", path(work, "large" + large)
        if time.monotonic() > deadline:
            print(f"LEFT OUT {before[:-2]}: the time is up")
            continue
        tiled(folder, base, big, names)
        print(before + ", ".join(f"{f} {os.path.getsize(path(folder, f)) / 1e6:.0f} MB" for f in names), flush=True)
        keep(folder)
        now = rows_of(a, folder, big, names, wic, more, [(f[-3:].upper().replace("JPG", "JPEG").replace("TIF", "TIFF"), f) for f in names], before=before)
        now = [p for p in now if re.search(a.rows, p.row)]
        take_turns(now, a.rounds, deadline, a.lock)
        parts += now
        keep(folder, writable=True)
        shutil.rmtree(folder)
    rows = table(parts)
    tell(rows, f"{a.name} held to 2 cores and 2 GB ({held.said}), {a.rounds} rounds")
    for p in parts:
        if p.who == "DFV" and p.said and not p.failed:
            print(f"STAGES {p.row} | {p.said.splitlines()[-1][:700]}")
    minutes = (time.monotonic() - begun) / 60
    with open(a.out, "w", encoding="utf-8") as f:
        json.dump(dict(name=a.name, platform=platform.platform(), date=time.strftime("%Y-%m-%d"), held=held.said, cannot_show=held.cannot, tools=tools, rounds=a.rounds, size=size, minutes=round(minutes, 1),
                       lacks=lacks, rows=rows, stages={p.row: p.said.splitlines()[-1] for p in parts if p.who == "DFV" and p.said}), f, indent=1)
    bad = failures(rows)
    print(*bad, f"{minutes:.1f} minutes in all", sep="\n")
    return bool(bad)


def failures(rows):
    """DFV's own: a picture that another program managed within the same limits, or that nobody else tried. (To refuse one whole, in words, is what it should do.)"""
    return [f"DFV in '{r['row']}': {r['dfv']['failed']}" for r in rows if r["verdict"] == "DFV FAILS" and (r["best"] or not r["others"])]


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
