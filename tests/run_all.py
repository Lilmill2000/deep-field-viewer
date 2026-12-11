"""Run every tests/test_*.py, each in a fresh Python process, and print one line per file.

    .venv\\Scripts\\python.exe tests\\run_all.py            all of them
    .venv\\Scripts\\python.exe tests\\run_all.py colour     only files with "colour" in the name

The tests are plain scripts with asserts (no pytest): a file passes when it
exits with code 0. A file that takes longer than LIMIT seconds counts as hung
and is stopped. The exit code of this runner is the number of files that failed.
"""
import glob
import os
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
LIMIT = 300   # seconds for one file


def main():
    wanted = sys.argv[1:]
    files = sorted(glob.glob(os.path.join(HERE, "test_*.py")))
    if wanted:
        files = [f for f in files if any(w in os.path.basename(f) for w in wanted)]
    failed = 0
    started = time.perf_counter()
    for path in files:
        name = os.path.basename(path)
        t = time.perf_counter()
        try:
            run = subprocess.run([sys.executable, path], cwd=os.path.dirname(HERE), timeout=LIMIT,
                                 stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
                                 encoding="utf-8", errors="replace")
            ok, output = run.returncode == 0, run.stdout
            verdict = "ok" if ok else f"FAILED (exit code {run.returncode})"
        except subprocess.TimeoutExpired as hung:
            ok, output = False, hung.stdout or ""
            if isinstance(output, bytes):
                output = output.decode("utf-8", "replace")
            verdict = f"FAILED (still running after {LIMIT} s; stopped)"
        print(f"{name:<28} {verdict:<10} {time.perf_counter() - t:6.1f} s", flush=True)
        if not ok:
            failed += 1
            for line in output.rstrip().splitlines()[-25:]:
                print("    | " + line)
    total = time.perf_counter() - started
    print(f"{len(files) - failed} of {len(files)} test files passed in {total:.0f} s")
    return failed


if __name__ == "__main__":
    sys.exit(main())
