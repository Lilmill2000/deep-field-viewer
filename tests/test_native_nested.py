"""dfv_core.dll called from inside its own callbacks, and by many threads at once, on a small pool.

A progress or band callback runs on the thread that made the call, while that
call's tasks hold threads of the DLL's pool and wait for it. A callback that
calls into the DLL again (to write a preview, to decode another file) used to
wait for those very threads: with every pool thread taken, for ever. Such a
call now does its work on the calling thread. And as many decodes at once as
the pool has threads used to be able to block each other for good.

Each case runs in a child process whose pool is set small (DFV_POOL_THREADS)
and which is given two minutes: a child that hangs fails the test.
Run on its own:  .venv\\Scripts\\python.exe tests\\test_native_nested.py
"""
import os
import subprocess
import sys
import tempfile
import threading
import time
from concurrent.futures import ThreadPoolExecutor

REPO = os.environ.get("DFV_ENGINE") or os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, REPO)

import numpy as np                    # noqa: E402


def picture(h, w, seed=1):
    r = np.random.default_rng(seed)
    yy, xx = np.mgrid[:h, :w]
    a = np.dstack([xx * 3 % 256, (yy * 5 + xx) % 256, (xx // 7 * 30 + yy // 3 * 11) % 256]).astype(np.uint8)
    a[: h // 3] = r.integers(0, 256, (h // 3, w, 3), dtype=np.uint8)
    return a


def child(folder):
    import native
    pool = int(os.environ["DFV_POOL_THREADS"])
    assert native.available and native.checks, "dfv_core.dll is older than native.py: build it with native\\build.ps1"
    assert native.pool_threads() == pool, f"the pool has {native.pool_threads()} threads, not {pool}"
    pic = picture(1800, 2400)                       # 13 MB: its PNG is unpacked in pieces on the pool
    small = pic[:300, :400]
    big = os.path.join(folder, "big.png")
    info = native.png_write(big, pic, threads=64)
    with open(big, "rb") as fh:
        data = fh.read()
    # The writer's tasks wait for the writing thread once they are two slabs a thread ahead
    # of it: a picture of more slabs than that, so that they do wait while a callback runs.
    tall = np.tile(pic, (6, 1, 1))                  # 78 MB
    outer = os.path.join(folder, "outer.png")
    native.png_write(outer, tall, threads=64)
    slabs = native.png_read_slabs(outer)
    assert slabs is not None and len(slabs["slabs"]) > 2 * pool, "the tall picture must have more slabs than twice the pool"

    def decoded(source, threads=0, like=pic, **kw):
        out = np.empty_like(like)
        assert native.png_decode(source, out, threads=threads, **kw) == {"rows": like.shape[0], "warning": None}
        return out

    assert np.array_equal(decoded(data), pic)
    assert pool < 4 or native._png_decode_units() > 0, "outside a callback the decode uses the pool"
    half = native.half(pic)
    shrunk = native.resize(pic, 600, 450, linear=True, threads=64)
    calls = []

    def everything():
        """Every kind of call, from wherever this is called."""
        calls.append(threading.get_ident())
        inner = os.path.join(folder, f"inner-{threading.get_ident()}.png")      # (threads do this side by side)
        assert native.png_write(inner, pic, threads=64)["bytes"] == info["bytes"]
        assert np.array_equal(decoded(inner), pic)
        assert native._png_decode_units() == 0, "a decode inside a callback keeps off the pool"
        assert np.array_equal(decoded(data, threads=64), pic)
        assert np.array_equal(native.half(pic), half)
        assert np.array_equal(native.resize(pic, 600, 450, linear=True, threads=64), shrunk)
        assert native.turned_crop(pic, (1200, 900, 800, 600), 7.5, 400, 300, threads=64).shape == (300, 400, 3)
        seen = []
        native.png_write(inner, small, threads=64, on_progress=seen.append)    # a callback of its own, served too
        os.remove(inner)
        assert seen and seen[-1] == 100

    def now_and_then(limit=3):
        count = [0]

        def callback(*_):
            count[0] += 1
            if count[0] <= limit:
                everything()
        return callback

    main = threading.get_ident()
    # from a write's progress callback: every pool thread the write has waits for this thread
    for threads in (64, 1):
        native.png_write(outer, tall, threads=threads, on_progress=now_and_then())
        assert np.array_equal(decoded(outer, like=tall), tall)
    # from a decode's band callback
    for threads in (0, 64, 1):
        assert np.array_equal(decoded(data, threads, band_rows=64, on_band=now_and_then()), pic)
    # from a resize's and a turned crop's progress callback
    assert np.array_equal(native.resize(pic, 600, 450, linear=True, threads=64, on_progress=now_and_then(2)), shrunk)
    native.turned_crop(pic, (1200, 900, 800, 600), 7.5, 400, 300, threads=64, on_progress=now_and_then(2))
    assert len(calls) == 3 * 2 + 3 * 3 + 2 + 2 and set(calls) == {main}, calls
    print(f"nested: {len(calls)} callbacks called back into the DLL")

    # Many calls at once, more than the pool has threads, some with callbacks that call back.
    def one(n):
        if n % 4 == 3:
            path = os.path.join(folder, f"t{n}.png")
            native.png_write(path, pic, threads=64, on_progress=now_and_then(1) if n % 8 == 7 else None)
            return np.array_equal(decoded(path), pic)
        return np.array_equal(decoded(data if n % 2 else big, [0, 64, 2][n % 3],
                                      on_band=now_and_then(1) if n % 5 == 0 else None), pic)

    for burst in (pool, 3 * pool):
        with ThreadPoolExecutor(burst) as crowd:
            start = threading.Barrier(burst)
            assert all(crowd.map(lambda n: (start.wait(), one(n))[1], range(burst)))
    print(f"crowd: {pool} and {3 * pool} calls at once all finished")


def main():
    started = time.perf_counter()
    for pool in (2, 4, 8):
        with tempfile.TemporaryDirectory(prefix="dfv-native-nested-") as folder:
            env = dict(os.environ, DFV_POOL_THREADS=str(pool))
            try:
                run = subprocess.run([sys.executable, os.path.abspath(__file__), "child", folder], env=env,
                                     capture_output=True, text=True, timeout=120)
            except subprocess.TimeoutExpired as exc:
                raise AssertionError(f"a pool of {pool} threads: the child hangs\n{exc.stdout}\n{exc.stderr}") from None
            assert run.returncode == 0, f"a pool of {pool} threads:\n{run.stdout}\n{run.stderr[-3000:]}"
            lines = run.stdout.splitlines()
            assert len(lines) == 2 and lines[0].startswith("nested: 19") and lines[1].startswith("crowd:"), run.stdout
    print("nested calls: png_write, png_decode, half, resize and turned_crop called from progress and band callbacks "
          "of calls that hold the pool all return, on pools of 2, 4 and 8 threads")
    print("crowds: as many calls at once as the pool has threads, and three times as many, all finish")
    print(f"test_native_nested: all passed in {time.perf_counter() - started:.1f} s")


if __name__ == "__main__":
    if len(sys.argv) > 2 and sys.argv[1] == "child":
        child(sys.argv[2])
    else:
        main()
