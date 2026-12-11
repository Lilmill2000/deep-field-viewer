"""dfv_core.dll when memory is short, and how much it takes.

Each case runs in a child process that Windows holds to a little more memory
than it has when the call is made (a job object). Working memory that is not
there must come back as Python's MemoryError, with the process alive and the
next call working: before DLL 2.2 Rust's allocator ended the process on the
spot. Files that only claim to need the memory (a slab or a row far bigger
than the file could unpack to) must be refused without asking for it, and a
large linear-light shrink must fit in a small, fixed amount.
Run on its own:  .venv\\Scripts\\python.exe tests\\test_native_memory.py
"""
import ctypes
import ctypes.wintypes as wt
import os
import struct
import subprocess
import sys
import time
import zlib

REPO = os.environ.get("DFV_ENGINE") or os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, REPO)

import numpy as np                    # noqa: E402

MB = 1 << 20
SIG = b"\x89PNG\r\n\x1a\n"


def chunk(tag, data):
    return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(data, zlib.crc32(tag)))


def ihdr(width, height, depth=8, colour=2, interlace=0):
    return chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, depth, colour, 0, 0, interlace))


def committed():
    """(bytes of memory this process has committed now, the most it ever had)."""
    class Counters(ctypes.Structure):
        _fields_ = [("cb", wt.DWORD), ("PageFaultCount", wt.DWORD)] + [(name, ctypes.c_size_t) for name in (
            "PeakWorkingSetSize", "WorkingSetSize", "QuotaPeakPagedPoolUsage", "QuotaPagedPoolUsage",
            "QuotaPeakNonPagedPoolUsage", "QuotaNonPagedPoolUsage", "PagefileUsage", "PeakPagefileUsage")]

    k32 = ctypes.WinDLL("kernel32", use_last_error=True)
    k32.GetCurrentProcess.restype = wt.HANDLE
    k32.K32GetProcessMemoryInfo.argtypes = [wt.HANDLE, ctypes.c_void_p, wt.DWORD]
    c = Counters()
    c.cb = ctypes.sizeof(c)
    assert k32.K32GetProcessMemoryInfo(k32.GetCurrentProcess(), ctypes.byref(c), c.cb), ctypes.get_last_error()
    return c.PagefileUsage, c.PeakPagefileUsage


def hold_to(extra):
    """From now on this process may commit `extra` bytes more than it has, and no more."""
    class Basic(ctypes.Structure):
        _fields_ = [("PerProcessUserTimeLimit", ctypes.c_int64), ("PerJobUserTimeLimit", ctypes.c_int64),
                    ("LimitFlags", wt.DWORD), ("MinimumWorkingSetSize", ctypes.c_size_t),
                    ("MaximumWorkingSetSize", ctypes.c_size_t), ("ActiveProcessLimit", wt.DWORD),
                    ("Affinity", ctypes.c_size_t), ("PriorityClass", wt.DWORD), ("SchedulingClass", wt.DWORD)]

    class Io(ctypes.Structure):
        _fields_ = [(name, ctypes.c_uint64) for name in ("a", "b", "c", "d", "e", "f")]

    class Extended(ctypes.Structure):
        _fields_ = [("Basic", Basic), ("Io", Io), ("ProcessMemoryLimit", ctypes.c_size_t),
                    ("JobMemoryLimit", ctypes.c_size_t), ("PeakProcessMemoryUsed", ctypes.c_size_t),
                    ("PeakJobMemoryUsed", ctypes.c_size_t)]

    k32 = ctypes.WinDLL("kernel32", use_last_error=True)
    k32.CreateJobObjectW.restype = wt.HANDLE
    k32.CreateJobObjectW.argtypes = [ctypes.c_void_p, wt.LPCWSTR]
    k32.SetInformationJobObject.argtypes = [wt.HANDLE, ctypes.c_int, ctypes.c_void_p, wt.DWORD]
    k32.AssignProcessToJobObject.argtypes = [wt.HANDLE, wt.HANDLE]
    k32.GetCurrentProcess.restype = wt.HANDLE
    job = k32.CreateJobObjectW(None, None)
    info = Extended()
    info.Basic.LimitFlags = 0x100           # JOB_OBJECT_LIMIT_PROCESS_MEMORY
    info.ProcessMemoryLimit = committed()[0] + extra
    assert k32.SetInformationJobObject(job, 9, ctypes.byref(info), ctypes.sizeof(info)), ctypes.get_last_error()
    assert k32.AssignProcessToJobObject(job, k32.GetCurrentProcess()), ctypes.get_last_error()


def slab_file(width, rows, honest):
    """A PNG of one slab said to hold `rows` rows of `width` pixels. Honest: it does (all
    black, so the file is small). Otherwise it holds a single short row."""
    raw = bytes(rows * (1 + 3 * width)) if honest else bytes(1 + 3 * 8)
    co = zlib.compressobj(6, zlib.DEFLATED, -15)
    piece = co.compress(raw) + co.flush()
    return (SIG + ihdr(width, rows) + chunk(b"dfSL", b"\x02" + struct.pack(">I", rows))
            + chunk(b"IDAT", b"\x78\x9c" + piece) + chunk(b"IDAT", struct.pack(">I", zlib.adler32(raw)))
            + chunk(b"IEND", b""))


def slabs_of(native, data, folder, name):
    path = os.path.join(folder, name)
    with open(path, "wb") as fh:
        fh.write(data)
    info = native.png_read_slabs(path)
    assert info is not None, "the slab file is not taken"
    return info


def child(what, folder):
    import native
    assert native.available and native.checks, "dfv_core.dll is older than native.py: build it with native\\build.ps1"
    small = slab_file(64, 48, True)
    small_info = slabs_of(native, small, folder, "small.png")
    small_out = np.full((48, 64, 3), 9, np.uint8)

    def still_works():
        native.png_read_slab(small, small_info, 0, small_out)
        assert not small_out.any(), "the slab reader does not work any more"
        out = np.empty((4, 4, 3), np.uint8)
        tiny = SIG + ihdr(4, 4) + chunk(b"IDAT", zlib.compress(bytes(4 * 13))) + chunk(b"IEND", b"")
        assert native.png_decode(tiny, out) == {"rows": 4, "warning": None} and not out.any()
        assert native.resize(np.full((40, 40, 3), 77, np.uint8), 20, 20, linear=True).mean() == 77

    if what == "slab":
        # A slab that really unpacks to 300 MB, with 100 MB to be had.
        width, rows = 10_000, 10_000
        data = slab_file(width, rows, True)
        info = slabs_of(native, data, folder, "big.png")
        out = np.empty((rows, width, 3), np.uint8)
        still_works()
        hold_to(100 * MB)
        try:
            native.png_read_slab(data, info, 0, out)
            print("slab: it was read")
        except MemoryError as exc:
            print(f"slab: MemoryError ({exc})")
        still_works()
        print("slab: the next calls work")
    elif what == "row":
        # Rows that really are 160 MB long (the decoder keeps two of them), with 220 MB to be
        # had: of the plain picture the second does not fit, of the interlaced one (twice as
        # wide, its buffer taken out of the 220 MB) not even the first. Either way some
        # memory is left for the other threads, which is not theirs to do without.
        files = []
        for interlace, width in ((0, 20_000_000), (1, 40_000_000)):
            raw = bytes(1 + 8 * width) if not interlace else b"".join(
                bytes(1 + 8 * -(-(width - xs) // dx)) for xs, dx in ((0, 8), (4, 8), (2, 4), (1, 2)))
            data = SIG + ihdr(width, 1, 16, 6, interlace) + chunk(b"IDAT", zlib.compress(raw, 6)) + chunk(b"IEND", b"")
            assert len(data) < 2 * MB
            files.append((interlace, width, data))
            del raw
        out = np.empty((1, files[0][1], 3), np.uint8)
        still_works()
        hold_to(220 * MB)
        for interlace, width, data in files:
            if interlace:
                del out
                out = np.empty((1, width, 3), np.uint8)
            for threads in (1, 0):
                try:
                    native.png_decode(data, out, threads=threads)
                    print(f"row (interlace {interlace}, threads {threads}): it was decoded")
                except MemoryError as exc:
                    print(f"row (interlace {interlace}, threads {threads}): MemoryError ({exc})")
        still_works()
        print("row: the next calls work")
    elif what == "lies":
        # Files that only say so: refused as damaged, and nothing is asked for.
        still_works()
        data = slab_file(12_000, 12_000, False)                  # "432 MB" in 30 bytes
        info = slabs_of(native, data, folder, "lie.png")
        wide = SIG + ihdr(30_000_000, 1, 16, 6) + chunk(b"IDAT", zlib.compress(bytes(9))) + chunk(b"IEND", b"")
        out = np.empty((12_000, 12_000, 3), np.uint8)
        row = np.empty((1, 30_000_000, 3), np.uint8)
        hold_to(60 * MB)
        before = max(committed())
        try:
            native.png_read_slab(data, info, 0, out)
            print("lies: the slab was read")
        except MemoryError:
            print("lies: MemoryError for the slab")
        except ValueError as exc:
            print(f"lies: the slab is refused ({exc})")
        try:
            native.png_decode(wide, row, threads=1)
            print("lies: the row was decoded")
        except MemoryError:
            print("lies: MemoryError for the row")
        except native.PngError as exc:
            print(f"lies: the row is refused, {exc.rows} rows ({exc})")
        print(f"lies: {(committed()[1] - before) / MB:.0f} MB taken")
        still_works()
        print("lies: the next calls work")
    elif what == "resize":
        # 250 times smaller in linear light on every thread: the memory does not grow with the shrink.
        yy, xx = np.mgrid[:500, :750]
        tile = np.dstack([xx * 5 % 256, (yy * 3 + xx) % 256, (xx // 7 * 30 + yy // 3 * 11) % 256]).astype(np.uint8)
        src = np.tile(tile, (16, 16, 1))                          # 12000 x 8000
        want = {(w, h, linear): native.resize(src[:2000, :3000], w, h, linear=linear, threads=32)
                for w, h in ((12, 8), (480, 320)) for linear in (False, True)}
        native.resize(src[:64, :64], 8, 8, linear=True, threads=32)   # the pool's threads exist now
        hold_to(100 * MB)
        before = max(committed())
        for linear in (True, False):
            for w, h in ((48, 32), (480, 320), (3000, 2000)):
                got = native.resize(src, w, h, linear=linear, threads=32)
                assert got.shape == (h, w, 3)
        for (w, h, linear), reference in want.items():
            assert np.array_equal(native.resize(src[:2000, :3000], w, h, linear=linear, threads=32), reference)
        print(f"resize: fits, {(committed()[1] - before) / MB:.0f} MB taken")
    elif what == "write":
        # A picture 120,000 pixels wide (a slab is 46 MB) saved with 60 MB to be had. DLLs
        # before 2.3 ended the process here ("memory allocation of ... failed"), so the
        # app's fallback to its Python writer never ran.
        width, rows = 120_000, 640
        pic = np.frombuffer(np.random.default_rng(3).bytes(rows * width * 3), np.uint8).reshape(rows, width, 3)
        path = os.path.join(folder, "wide.png")
        still_works()
        native.png_write(os.path.join(folder, "warm.png"), pic[:8, :64], threads=8)
        hold_to(60 * MB)
        try:
            native.png_write(path, pic, threads=28)
            print("write: it was written")
        except MemoryError as exc:
            print(f"write: MemoryError ({exc})")
        print(f"write: left behind {os.path.exists(path)}")
        still_works()
        native.png_write(os.path.join(folder, "small.png"), pic[:64, :64], threads=8)
        print("write: the next calls work")
    elif what == "bound":
        # The writer keeps what is in flight near 1 GB whatever the width: 20 slabs of 46 MB
        # of noise on 28 threads (DLL 2.2 held three of them per thread, 2.7 GB).
        width, rows = 120_000, 2560
        pic = np.empty((rows, width, 3), np.uint8)     # filled a slab at a time: no peak before the write
        rng = np.random.default_rng(4)
        for y in range(0, rows, 128):
            pic[y:y + 128] = np.frombuffer(rng.bytes(128 * width * 3), np.uint8).reshape(128, width, 3)
        path = os.path.join(folder, "bound.png")
        native.png_write(os.path.join(folder, "warm.png"), pic[:8, :64], threads=28)
        before = max(committed())
        native.png_write(path, pic, threads=28)
        taken = (committed()[1] - before) / MB
        info = native.png_read_slabs(path)
        assert (info["width"], info["height"], len(info["slabs"])) == (width, rows, 20), info
        for index in (0, 19):
            out = np.empty((128, width, 3), np.uint8)
            native.png_read_slab(np.fromfile(path, np.uint8), info, index, out)
            assert np.array_equal(out, pic[index * 128:(index + 1) * 128]), index
        os.remove(path)
        print(f"bound: {taken:.0f} MB taken")
    else:
        raise SystemExit(f"unknown case {what!r}")


def main():
    import shutil
    import tempfile

    started = time.perf_counter()
    folder = tempfile.mkdtemp(prefix="dfv-native-memory-")
    try:
        said = {}
        for what in ("slab", "row", "lies", "resize", "write", "bound"):
            run = subprocess.run([sys.executable, os.path.abspath(__file__), "child", what, folder],
                                 capture_output=True, text=True, timeout=600)
            code = run.returncode & 0xFFFFFFFF
            assert run.returncode == 0, (f"{what}: the child ended with code 0x{code:08X}"
                                         f"{' (the process was aborted)' if code == 0xC0000409 else ''}\n"
                                         f"{run.stdout}\n{run.stderr[-2000:]}")
            said[what] = run.stdout.splitlines()
        assert said["slab"][0].startswith("slab: MemoryError") and "memory" in said["slab"][0], said["slab"]
        assert said["slab"][-1] == "slab: the next calls work", said["slab"]
        rows = [line for line in said["row"] if line.startswith("row (")]
        assert len(rows) == 4 and all("MemoryError" in line and "memory" in line for line in rows), said["row"]
        assert said["row"][-1] == "row: the next calls work", said["row"]
        assert "the slab is refused" in said["lies"][0] and "damaged" in said["lies"][0], said["lies"]
        assert "the row is refused, 0 rows" in said["lies"][1], said["lies"]
        taken = float(said["lies"][2].split()[1])
        assert taken < 8, f"refusing the lying files took {taken} MB"
        assert said["lies"][-1] == "lies: the next calls work", said["lies"]
        assert said["resize"][0].startswith("resize: fits"), said["resize"]
        used = float(said["resize"][0].split()[2])
        assert said["write"][0].startswith("write: MemoryError") and "memory" in said["write"][0], said["write"]
        assert said["write"][1] == "write: left behind False", said["write"]
        assert said["write"][-1] == "write: the next calls work", said["write"]
        in_flight = float(said["bound"][0].split()[1])
        assert in_flight < 1024 + 192, f"the PNG writer took {in_flight:.0f} MB for a 120,000 px wide picture"
        print("PNG writer: a 120,000 px wide picture with 60 MB to be had raises MemoryError, leaves no file, "
              f"and the next calls work; with room it holds {in_flight:.0f} MB in flight")
        print("out of memory: a 300 MB slab with 100 MB to be had and 160 MB rows with 220 MB raise MemoryError; the next calls work")
        print(f"lying files: a slab and a row that only claim hundreds of megabytes are refused as damaged ({taken:.0f} MB taken)")
        print(f"resize: 12000 x 8000 to 48 x 32 and up, linear light, 32 threads, within 100 MB ({used:.0f} MB taken)")
        print(f"test_native_memory: all passed in {time.perf_counter() - started:.1f} s")
    finally:
        shutil.rmtree(folder, True)


if __name__ == "__main__":
    if len(sys.argv) > 3 and sys.argv[1] == "child":
        child(sys.argv[2], sys.argv[3])
    else:
        main()
