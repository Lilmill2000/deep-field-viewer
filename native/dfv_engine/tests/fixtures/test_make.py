"""Checks make.py (PHASE1_DESIGN.md §9, T8, "Done when"):

  1. Running it twice gives identical files (two runs into two scratch
     folders, compared name by name and byte by byte).
  2. It refuses to run while a benchmark process is up: a stand-in process
     whose command line matches the §0.1 check is started for a few seconds,
     make.py must exit with its refusal code, name that process and write
     nothing.

Run with the repository's own environment:

    .venv\\Scripts\\python.exe native\\dfv_engine\\tests\\fixtures\\test_make.py

Like make.py itself, it does nothing while a real benchmark is running.
"""
import filecmp
import os
import shutil
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
MAKE = os.path.join(HERE, "make.py")
sys.path.insert(0, HERE)
import make  # noqa: E402


def run_make(out):
    return subprocess.run([sys.executable, MAKE, "--out", out], capture_output=True, text=True, timeout=1800)


def same_files(a, b):
    names_a, names_b = sorted(os.listdir(a)), sorted(os.listdir(b))
    assert names_a == names_b, (set(names_a) ^ set(names_b))
    _, mismatch, errors = filecmp.cmpfiles(a, b, names_a, shallow=False)
    assert not mismatch and not errors, (mismatch, errors)
    return len(names_a)


def main():
    if make.benchmark_processes():
        print("test_make.py: a benchmark is running; not testing now", file=sys.stderr)
        return make.REFUSED
    scratch = tempfile.mkdtemp(prefix="dfv-fixtures-")
    try:
        first, second = os.path.join(scratch, "first"), os.path.join(scratch, "second")
        for out in (first, second):
            done = run_make(out)
            assert done.returncode == 0, (done.returncode, done.stdout[-2000:], done.stderr[-2000:])
        count = same_files(first, second)
        fixtures = sum(1 for name in os.listdir(first) if name.endswith(".expect.json"))
        assert fixtures >= 100, fixtures
        print(f"twice: identical ({count} files, {fixtures} fixtures)")

        # A stand-in "benchmark": its command line matches the §0.1 pattern.
        refused = os.path.join(scratch, "refused")
        stand_in = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(60)", "open_bench-stand-in"])
        try:
            deadline = time.monotonic() + 30
            while not any(pid == stand_in.pid or "open_bench-stand-in" in command
                          for pid, command in make.benchmark_processes()):
                assert time.monotonic() < deadline, "the stand-in never showed up in the benchmark check"
                time.sleep(0.5)
            done = run_make(refused)
        finally:
            stand_in.kill()
            stand_in.wait()
        assert done.returncode == make.REFUSED, (done.returncode, done.stdout[-2000:], done.stderr[-2000:])
        assert "benchmark is running" in done.stderr and "open_bench-stand-in" in done.stderr, done.stderr
        assert not os.path.exists(refused), "make.py wrote files while a benchmark was running"
        print("benchmark running: refused, nothing written")
    finally:
        shutil.rmtree(scratch, ignore_errors=True)
    print("test_make.py: all passed")
    return 0


if __name__ == "__main__":
    sys.exit(main())
