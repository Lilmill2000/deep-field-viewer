"""Run a built Deep Field Viewer's --self-test and check what it reports.

    python packaging/check_self_test.py EXE IMAGE OUTDIR [--load-how TEXT] [--no-native]

Fails (exit code 1, with the reason) unless the self-test passed and:
- the app is the frozen build, and opened IMAGE by a reader whose name holds
  TEXT (e.g. "deflate TIFF": not libvips' slower road);
- dfv_core.dll is loaded and does the half-size copies, the PNG writing and
  reading, and the resizing and turning of crops (skipped with --no-native);
- every format the self-test saves came back through the reader meant for
  it, which shows the codec modules the app relies on are in the build.
"""
import json
import os
import subprocess
import sys

# format saved -> text the reader's name must hold when it is opened again
READ_BACK = {"jpeg": "parallel JPEG", "png": "parallel PNG", "tiff": "TIFF", "webp": "WEBP",
             "jxl": "JPEG XL via imagecodecs", "avif": "AVIF via imagecodecs",
             "jp2": "JPEG 2000 via imagecodecs", "jxr": "JPEG XR", "gif": "GIF",
             "bmp": "BMP via imagecodecs", "tga": "TGA via imagecodecs", "qoi": "QOI via imagecodecs",
             "ppm": "PPM", "fits": "FITS"}
WITHOUT_DLL = {"jpeg": "JPEG", "png": "PNG"}     # what changes when dfv_core.dll is missing


def main(argv):
    import argparse
    parser = argparse.ArgumentParser(description="Run a built app's --self-test and check its report.")
    parser.add_argument("exe")
    parser.add_argument("image")
    parser.add_argument("out")
    parser.add_argument("--load-how", help="text the name of IMAGE's reader must hold")
    parser.add_argument("--no-native", action="store_true", help="don't require dfv_core.dll")
    a = parser.parse_args(argv)
    exe, image, out, native = os.path.abspath(a.exe), a.image, a.out, not a.no_native
    os.makedirs(out, exist_ok=True)
    report_path = os.path.join(out, "self-test.json")
    if os.path.exists(report_path):
        os.remove(report_path)
    run = subprocess.run([exe, "--self-test", os.path.abspath(image), os.path.abspath(out)], timeout=900)
    if not os.path.exists(report_path):
        sys.exit(f"The self-test wrote no report (exit code {run.returncode})")
    with open(report_path, encoding="utf-8") as fh:
        r = json.load(fh)
    load, nat = r.get("load") or {}, r.get("native") or {}
    print(f"version {r.get('version')}, frozen {r.get('frozen')}, ok {r.get('ok')}, exit code {run.returncode}")
    print(f"load: {load.get('how')} {load.get('size')} in {load.get('seconds')} s, {load.get('workers')} workers")
    print("native: " + ", ".join(f"{k} {nat.get(k)}" for k in
                                 ("dll", "problem", "cpu", "threads", "half", "png_write", "png_read", "resize",
                                  "turned_crop")))
    for row in r.get("formats") or []:
        print(f"  {row['format']:<5} {'lossless' if row.get('lossless') else '':<8} "
              f"{row.get('seconds', 0):7.3f} s {row.get('bytes', 0):>10,} B  {row.get('how')}  "
              f"max diff {row.get('max_diff')}")
    problems = []
    if run.returncode != 0 or not r.get("ok"):
        problems.append("the self-test failed:\n" + (r.get("error") or "(no error recorded)"))
    if not r.get("frozen"):
        problems.append("this is not the frozen build")
    want = a.load_how
    if want and want not in str(load.get("how")):
        problems.append(f"{os.path.basename(image)} was read as {load.get('how')!r}, not by {want!r}")
    if native:
        if not nat.get("dll"):
            problems.append(f"dfv_core.dll is not loaded: {nat.get('problem')}")
        for job in ("half", "png_write", "png_read", "resize", "turned_crop"):
            if nat.get(job) != "native":
                problems.append(f"{job} is done by {nat.get(job)}, not dfv_core.dll")
        for name, done in (nat.get("round_trip") or {}).items():
            if isinstance(done, dict) and done.get("resampler") != "dfv_core":
                problems.append(f"{name} was resampled by {done.get('resampler')}")
    for row in r.get("formats") or []:
        if row["format"] in ("pdf", "ico"):
            continue
        expect = READ_BACK.get(row["format"])
        if not native and row["format"] in WITHOUT_DLL:
            expect = WITHOUT_DLL[row["format"]]
        if expect and expect not in str(row.get("how")):
            problems.append(f"{row['format']} came back through {row.get('how')!r}, expected {expect!r}")
    if problems:
        print("\nSELF-TEST CHECK FAILED:\n- " + "\n- ".join(problems))
        return 1
    print("self-test check passed")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
