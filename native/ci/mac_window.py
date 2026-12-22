"""The window's macOS side on a Mac nobody sits at (P6-L3a): the program's tests, how
long words and changes take, what the screen shows, which functions are asked for.

    python3 native/ci/mac_window.py [--pictures]

What is measured is printed; what must hold and doesn't ends it with 1. --pictures puts
the pictures into the log, for whoever wants to look at them (`tar -xz` of the base64).
"""
import argparse
import base64
import glob
import io
import json
import os
import re
import shutil
import statistics
import subprocess
import sys
import tarfile
import tempfile
import time

NATIVE = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
ENV = {**os.environ, "CARGO_PROFILE_RELEASE_LTO": "off", "CARGO_PROFILE_RELEASE_CODEGEN_UNITS": "16"}
OLDEST = (11, 0)
faults = []


def cargo(*what):
    return ["cargo", *what, "-p", "dfv_app", "--release", "--locked", "--target-dir", "target/quick"]


def crash(since):
    """Where a program that was ended by the system was: the system's own report of it."""
    folder = os.path.expanduser("~/Library/Logs/DiagnosticReports")
    for _ in range(20):  # (it is written a moment later)
        new = [f for f in glob.glob(folder + "/*.ips") if os.path.getmtime(f) >= since]
        if new:
            break
        time.sleep(1)
    for f in new[:2]:
        text = open(f, encoding="utf-8", errors="replace").read()
        try:
            report = json.loads(text[text.index("\n"):])
            thread = report["threads"][report["faultingThread"]]
            images = [i.get("name", "?") for i in report["usedImages"]]
            print(f"CRASH {report.get('exception')} {report.get('termination')} {report.get('asi')}")
            for frame in thread["frames"][:25]:
                print(f"    {images[frame['imageIndex']]} {frame.get('symbol', hex(frame['imageOffset']))}")
        except (ValueError, KeyError, IndexError) as e:
            print(f"CRASH {f}: {e!r}\n{text[:3000]}")
    if not new:
        print("CRASH: no report of it")


def run(what, seconds=900, **env):
    """Its output; a fault when it fails."""
    began = time.time()
    r = subprocess.run(what, cwd=NATIVE, env={**ENV, **env}, timeout=seconds, text=True, errors="replace",
                       stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    if r.returncode:
        faults.append(f"{' '.join(os.path.basename(str(w)) for w in what[:3])}: code {r.returncode}")
        print("FAULT " + faults[-1], flush=True)
    if r.returncode < 0:
        crash(began)
    return r.stdout


def group(title, text):
    print(f"::group::{title}\n{text}\n::endgroup::" if title else text, flush=True)


def version(text):
    """macOS 10.13, 10_13 or _101300 as numbers."""
    m = re.match(r"_?(\d+)[._](\d+)", text)
    if m:
        return int(m[1]), int(m[2])
    m = re.match(r"_?(\d\d)(\d\d)\d\d$", text)
    return (int(m[1]), int(m[2])) if m else (int(text), 0)


def functions(program):
    """Everything the program asks the frameworks for, with the macOS each came with, by Apple's own headers."""
    sdk = subprocess.run(["xcrun", "--show-sdk-path"], capture_output=True, text=True).stdout.strip()
    asked = re.findall(r"\(undefined\)(?: weak)? external _(\S+) \(from (\w+)\)", subprocess.run(["nm", "-um", program], capture_output=True, text=True).stdout)
    headers = {}
    said = {}
    for name, library in sorted(set(asked)):
        folder = f"{sdk}/System/Library/Frameworks/{library}.framework/Headers"
        if not os.path.isdir(folder):
            continue
        if library not in headers:
            headers[library] = "\n".join(open(f, encoding="utf-8", errors="replace").read() for f in sorted(glob.glob(folder + "/**/*.h", recursive=True)))
        since = None
        for m in re.finditer(rf"\b{re.escape(name)}\b", headers[library]):
            end = headers[library].find(";", m.end())
            text = headers[library][m.end():min(end, m.end() + 900)]
            v = re.search(r"(?:macosx?\s*\(\s*|_AVAILABLE(?:_STARTING|_MAC)?\s*\(\s*)([\d._]+)", text)
            if v:
                since = version(v[1])
                break
        said.setdefault(library, []).append(f"{name} {'.'.join(map(str, since)) if since else '(always)'}")
        if since and since > OLDEST:
            faults.append(f"{name} came with macOS {since[0]}.{since[1]}, and {'.'.join(map(str, OLDEST))} is the oldest")
    for library, names in said.items():
        print(f"ASKED {library}: {', '.join(names)}")
    if len(said) < 4:
        faults.append(f"the program's functions could not be read: {list(said)}")


def found(pattern, text, what):
    m = re.search(pattern, text, re.M)
    if not m:
        faults.append(f"{what} isn't told")
        print(f"FAULT {what} isn't told:\n{text[-1500:]}")
    return m


def linking():
    """(For the first run only: what a framework costs a program at its start.)"""
    folder = tempfile.mkdtemp()
    open(f"{folder}/m.c", "w").write("int main(void) { return 0; }")
    ways = {"nothing": [], "words and layer": ["CoreText", "CoreGraphics", "QuartzCore", "IOSurface", "CoreFoundation"], "AppKit": ["AppKit"]}
    for i, (_, names) in enumerate(ways.items()):
        subprocess.run(["clang", "-O2", "-o", f"{folder}/m{i}", f"{folder}/m.c", "-lobjc"] + [f"-Wl,-needed_framework,{n}" for n in names], check=True)
    took = {w: [] for w in ways}
    for _ in range(150):
        for i, w in enumerate(ways):
            t = time.perf_counter()
            subprocess.run([f"{folder}/m{i}"])
            took[w].append((time.perf_counter() - t) * 1e3)
    for w, v in took.items():
        print(f"START with {w}: median {statistics.median(v):.2f} ms, least {min(v):.2f}")


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--pictures", action="store_true")
    a = parser.parse_args()
    built = {}
    r = subprocess.run(cargo("test") + ["--no-run", "--message-format", "json-render-diagnostics"], cwd=NATIVE, env=ENV, stdout=subprocess.PIPE, text=True)
    for line in r.stdout.splitlines():
        m = json.loads(line)
        if m.get("executable"):
            built[m["target"]["name"]] = m["executable"]
    if r.returncode or "dfv_app" not in built or "mac_window" not in built:
        raise SystemExit(f"the tests can't be built: {built}")
    viewer = built["dfv_app"]

    for name, program in sorted(built.items()):
        if name == "mac_window":
            continue
        out = run([program])
        group(f"tests of {name}", out)
        result = re.findall(r"^test result.*$", out, re.M)
        print(f"TESTS {name}: {' | '.join(result) or 'it ended before its tests did'}")
        for test in re.findall(r"^test (\S+) \.\.\. FAILED$", out, re.M):
            print(f"::error::{test}")
        if not result:  # (one of them has taken the others with it: which?)
            names = re.findall(r"^(\S+): test$", run([program, "--list"]), re.M)
            for test in [n for n in names if "mac_" in n]:
                print("\n".join(run([program, test, "--exact", "--nocapture"]).splitlines()[-12:]))

    def alone(name, **env):
        return run([viewer, name, "--ignored", "--exact", "--nocapture", "--test-threads=1"], **env)

    first = [m[1].split() for m in (found(r"FIRST (.*)$", alone("viewer::os::mac_tests::the_first_words"), "the first words") for _ in range(25)) if m]
    first = [dict(zip(w[0::2], map(float, w[1::2]))) for w in first]
    for key in first[0] if first else ():
        v = sorted(f[key] for f in first)
        print(f"WORDS {key}: median {statistics.median(v):.3f} ms, least {v[0]:.3f}, most {v[-1]:.3f} ({len(v)} fresh processes)")
    group("", alone("viewer::os::null_tests::measure_the_redraw"))
    for dpi in ("96", "192"):
        lines = [m[0] for m in (found(r"PANEL .*", alone("viewer::ui::tests::how_long", DFV_DPI=dpi), "the panel") for _ in range(5)) if m]
        if lines:
            print(f"{dpi} dpi: {sorted(lines)[len(lines) // 2]}")
    for way in ("a colour in a context", "in a context", "Core Image"):
        print("\n".join(re.findall(r"WAY .*", alone("viewer::os::mac_tests::other_ways_to_draw", DFV_WAY=way))))
    print("\n".join(re.findall(r"LIES .*", alone("viewer::os::mac_tests::where_a_picture_lies"))))

    folder = tempfile.mkdtemp()
    try:
        out = run([built["mac_window"], folder], 300)
        group("a window", out)
        if "MENU works" not in out:
            faults.append("the menu bar")
    except subprocess.TimeoutExpired as e:
        faults.append("the window's program didn't end")
        print((e.stdout or b"").decode(errors="replace"))
    out = run([viewer, "keep_nothing", "--nocapture", "--test-threads=1"], 600)
    print("\n".join(re.findall(r".*KB more$|^test result.*", out, re.M)))
    out = run(["leaks", "--atExit", "--", viewer, "keep_nothing", "--test-threads=1"], 600)
    print("LEAKS " + " | ".join(re.findall(r"^Process.*leak.*$|^test .*$", out, re.M)))
    functions(viewer)
    linking()

    if a.pictures:
        run([viewer, "every_state"], DFV_KEEP_SHOTS="1")
        for f in glob.glob(f"{NATIVE}/dfv_app/src/viewer/os/null_tests/*.png"):
            shutil.copy(f, folder)
        for what in ("os::mac_tests", "ui::tests", "tools::panel::tests"):
            alone(f"viewer::{what}::to_look_at", DFV_LOOK=folder)
        data = io.BytesIO()
        with tarfile.open(fileobj=data, mode="w:gz") as tar:
            tar.add(folder, "pictures")
        group("pictures", "PICTURES\n" + base64.encodebytes(data.getvalue()).decode() + "THE END")
    for fault in faults:
        print("::error::" + fault)
    return bool(faults)


if __name__ == "__main__":
    sys.exit(main())
