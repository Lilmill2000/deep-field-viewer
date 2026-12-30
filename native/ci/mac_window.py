"""The window's macOS side on a Mac nobody sits at (P6-L3a): the program's tests, what
the screen shows, which functions are asked for, how long words and changes take.

    python3 native/ci/mac_window.py [--pictures] [--times [window]]

What is measured is printed; what must hold and doesn't ends it with 1. --pictures puts
the pictures into the log, for whoever wants to look at them (`tar -xz` of the base64).

The tests are built quickly. --times builds what is timed as the program is, which takes
5 minutes more on GitHub's M1 and 17 on its Intel Mac: quickly built, without
optimisation across units, a loop over pixels takes ten times as long. --times window
builds and times the layer alone, in half of that.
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
QUICK = {"CARGO_PROFILE_RELEASE_LTO": "off", "CARGO_PROFILE_RELEASE_CODEGEN_UNITS": "16"}
OLDEST = (11, 0)
faults = []


def build(what, folder, **env):
    """The programs that `cargo what` makes, by their names."""
    began, built = time.time(), {}
    r = subprocess.run(["cargo", *what, "-p", "dfv_app", "--release", "--locked", "--target-dir", folder, "--message-format", "json-render-diagnostics"],
                       cwd=NATIVE, env={**os.environ, **env}, stdout=subprocess.PIPE, text=True)
    for line in r.stdout.splitlines():
        m = json.loads(line)
        if m.get("executable"):
            built[m["target"]["name"]] = m["executable"]
    if r.returncode or not built:
        raise SystemExit(f"cargo {' '.join(what)}: code {r.returncode}, {built}")
    print(f"BUILT {', '.join(sorted(built))} into {folder} in {time.time() - began:.0f} s", flush=True)
    return built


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
    r = subprocess.run(what, cwd=NATIVE, env={**os.environ, **env}, timeout=seconds, text=True, errors="replace",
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
    """macOS 10.13, 10_13 or 14 as numbers."""
    m = re.match(r"(\d+)(?:[._](\d+))?", text)
    return int(m[1]), int(m[2] or 0)


# What an availability macro says of macOS: by name, or as its first number.
SINCE = re.compile(r"\bmacosx?\s*(?:\(|,(?:\s*strict\s*,)?\s*introduced\s*=)\s*(\d\d(?:[._]\d+)*)\b|\b__MAC_(\d+_\d+)"
                   r"|\bAVAILABLE_MAC_OS_X_VERSION_(\d+_\d+)"
                   r"|\b(?!\w*(?:(?<![A-Z])IOS(?![A-Z])|TVOS|WATCHOS))\w*(?:AVAILABLE|DEPRECATED)\w*\s*\(\s*(\d\d(?:[._]\d+)*)\b")


def since(text):
    m = SINCE.search(text)
    return version(next(filter(None, m.groups()))) if m else None


def after(text, at):
    """Where the bracket that opens at `at` ends."""
    depth = 0
    for m in re.compile(r"[()]").finditer(text, at):
        depth += 1 if m[0] == "(" else -1
        if not depth:
            return m.end()
    return len(text)


def declared(names, header):
    """Which of `names` a header declares, each with the macOS its own declaration says (None: it says none)."""
    header = re.sub(r"/\*.*?\*/|//[^\n]*", " ", header, flags=re.S)
    header = re.sub(r"\\\r?\n", " ", header)
    header = re.sub(r"(?m)^[ \t]*#.*$", " ", header)
    header = re.sub(r'@?"(?:[^"\\\n]|\\.)*"', " ", header)
    found, around = {}, []
    # (An inline function's body is cut into statements too: none of them is a declaration.)
    for text in re.split(r"[;{}]|@end\b", header):
        while m := re.search(r"\b\w*_AVAILABLE_(?:BEGIN\s*(?=\()|END\b)", text):
            if m[0].endswith("END"):
                around, end = around[:-1], m.end()
            else:
                end = after(text, m.end())
                around = around + [since(text[m.start():end])]
            text = text[:m.start()] + " " + text[end:]
        for name in names.intersection(re.findall(r"\w+", text)):
            m = re.search(rf"\b{re.escape(name)}\b\s*", text)
            before, rest = text[:m.start()], text[m.end():]
            if rest.startswith("("):
                rest = rest[after(rest, 0):]
            elif rest and not re.match(r"[A-Za-z_\[]", rest):
                continue
            if before.count("(") != before.count(")"):
                continue  # (an argument of another's)
            # What stands before it is a type, and macros with their brackets.
            kind = before
            while k := re.search(r"\b\w+\s*\(", kind):
                kind = kind[:k.start()] + " " + kind[after(kind, k.end() - 1):]
            if not re.fullmatch(r"[\w\s*]*\w[\w\s*]*", kind) or re.match(r"\s*(?:typedef|return|else)\b", kind):
                continue
            says = since(before + " " + rest) or next(filter(None, reversed(around)), None)
            found[name] = max(filter(None, (found.get(name), says)), default=None)
    return found


# Apple's headers say nothing of when these came: all of them were in macOS before 10.5.
ALWAYS = """CFAllocatorCreate CFAttributedStringCreate CFDataCreateWithBytesNoCopy CFDictionaryCreate CFDictionaryGetValue CFNumberCreate CFNumberGetValue
CFRelease CFStringCreateWithBytes kCFAllocatorNull kCFBooleanTrue kCFNull kCFTypeDictionaryKeyCallBacks kCFTypeDictionaryValueCallBacks""".split()


def functions(program):
    """Everything the program asks the system for, with the macOS each came with, by Apple's own headers."""
    sdk = subprocess.run(["xcrun", "--show-sdk-path"], capture_output=True, text=True).stdout.strip()
    symbols = subprocess.run(["nm", "-um", program], capture_output=True, text=True).stdout
    asked, seen = {}, 0
    for weak, name, library in re.findall(r"\(undefined\)( weak)? external _(\S+) \(from (\w+)\)", symbols):
        if weak:
            print(f"ASKED {library}: {name}, but the program starts without it; it has to look before it calls")
            continue
        asked.setdefault(library, set()).add(name.split("$")[0] if library == "libSystem" else name)
    for library, names in sorted(asked.items()):
        framework = f"{sdk}/System/Library/Frameworks/{library}.framework/Headers"
        if library == "libSystem":
            files = [f for f in glob.glob(f"{sdk}/usr/include/**/*.h", recursive=True) if "/c++/" not in f]
        elif os.path.isdir(framework):
            files = glob.glob(framework + "/**/*.h", recursive=True)
        else:
            print(f"ASKED {library}: {len(names)} names, not looked up: {', '.join(sorted(names))}")
            continue
        came, told = {}, {}
        for f in sorted(files):
            header = open(f, encoding="utf-8", errors="replace").read()
            here = names.intersection(re.findall(r"\w+", header))
            for name in here:
                told[name] = told.get(name, "") + "".join(f"\n    {os.path.basename(f)}: {line.strip()[:200]}" for line in header.splitlines() if name in line)
            for name, says in (declared(here, header).items() if here else ()):
                came[name] = max(filter(None, (came.get(name), says)), default=None)
        if library == "libSystem":  # (Most of C has no date.)
            print(f"ASKED {library}: {len(names)} names, {len(came)} declared, those with a date:")
            names = {n for n in names if came.get(n)}
        else:
            seen += 1
        print(f"ASKED {library}: " + ", ".join(f"{n} {'.'.join(map(str, came.get(n) or ['(no date)']))}" for n in sorted(names)))
        for name, wrong in too_new(names, came):
            faults.append(wrong)
            print(f"FAULT {wrong}{told.get(name, '')[:2000]}")
    if seen < 4:
        faults.append(f"the program's functions could not be read: {sorted(asked)}")


def too_new(names, came):
    """Which of `names` are wrong, and why; the headers say `came` of them."""
    wrong = []
    for name in sorted(names):
        says = came.get(name)
        if says and says > OLDEST:
            wrong.append((name, f"{name} came with macOS {says[0]}.{says[1]}, and {'.'.join(map(str, OLDEST))} is the oldest"))
        elif not says and name not in ALWAYS:
            wrong.append((name, f"{name}: {'no date in its declaration' if name in came else 'no declaration found'}; look up when it came, and add it to ALWAYS if that was before macOS 11"))
    return wrong


def found(pattern, text, what):
    m = re.search(pattern, text, re.M)
    if not m:
        faults.append(f"{what} isn't told")
        print(f"FAULT {what} isn't told:\n{text[-1500:]}")
    return m


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--pictures", action="store_true")
    parser.add_argument("--times", nargs="?", const="all", choices=("all", "window"))
    a = parser.parse_args()
    built = build(["test", "--no-run"], "target/quick", **QUICK)
    viewer = built["dfv_app"]

    for name, program in sorted(built.items()):
        if name in ("mac_window", "dfv_console"):  # (an example; Windows' alone)
            continue
        out = run([program])
        group(f"tests of {name}", out)
        result = re.findall(r"^test result.*$", out, re.M)
        if name == "cli_batch" and not os.path.exists(f"{NATIVE}/target/fixtures/jxl_lossless_anim.jxl"):
            print("(One of its tests needs a file of target/fixtures, which isn't there.)")
        print(f"TESTS {name}: {' | '.join(result) or 'it ended before its tests did'}")
        for test in re.findall(r"^test (\S+) \.\.\. FAILED$", out, re.M):
            print(f"::error::{test}")
        if not result:  # (one of them has taken the others with it: which?)
            names = re.findall(r"^(\S+): test$", run([program, "--list"]), re.M)
            for test in [n for n in names if "mac_" in n]:
                print("\n".join(run([program, test, "--exact", "--nocapture"]).splitlines()[-12:]))

    timed, window = viewer, built["mac_window"]
    if a.times == "all":
        timed = build(["test", "--no-run", "--bin", "dfv_app"], "target")["dfv_app"]
    if a.times:
        window = build(["build", "--example", "mac_window"], "target")["mac_window"]

    def alone(name, program=timed, **env):
        return run([program, name, "--ignored", "--exact", "--nocapture", "--test-threads=1"], **env)

    if a.times == "all":
        for how, env in (("", {}), (", warmed up", {"DFV_WARM": "1"})):
            first = [m[1].split() for m in (found(r"FIRST (.*)$", alone("viewer::os::mac_tests::the_first_words", **env), "the first words") for _ in range(25)) if m]
            first = [dict(zip(w[0::2], map(float, w[1::2]))) for w in first]
            for key in first[0] if first else ():
                v = sorted(f[key] for f in first)
                print(f"WORDS {key}{how}: median {statistics.median(v):.3f} ms, least {v[0]:.3f}, most {v[-1]:.3f} ({len(v)} fresh processes)")
        group("", alone("viewer::os::null_tests::measure_the_redraw"))
        for dpi in ("96", "192"):
            lines = [m[0] for m in (found(r"PANEL .*", alone("viewer::ui::tests::how_long", DFV_DPI=dpi), "the panel") for _ in range(5)) if m]
            if lines:
                print(f"{dpi} dpi: {sorted(lines)[len(lines) // 2]}")
    folder = tempfile.mkdtemp()
    try:
        out = run([window, folder], 300)
        if not a.times:
            print("(Quickly built: how long things take in it says nothing about the program.)")
        group("a window", out)
        if "MENU works" not in out:
            faults.append("the menu bar")
    except subprocess.TimeoutExpired as e:
        faults.append("the window's program didn't end")
        print((e.stdout or b"").decode(errors="replace"))
    out = run(["leaks", "--atExit", "--", viewer, "keep_nothing", "--nocapture", "--test-threads=1"], 600, DFV_TEST_ALONE="1")
    print("\n".join(re.findall(r"[\d,]+ \w+ later: .*KB more$", out, re.M)))
    print("LEAKS " + " | ".join(re.findall(r"^Process.*leak.*$|^test result.*$", out, re.M)))
    functions(viewer)

    if a.pictures:
        run([viewer, "every_state"], DFV_KEEP_SHOTS="1")
        for f in glob.glob(f"{NATIVE}/dfv_app/src/viewer/os/null_tests/*.png"):
            shutil.copy(f, folder)
        run([viewer, "viewer::tools::dialog::tests::shots_to_look_at", "--exact"], DFV_SHOTS=folder)
        for what in ("os::mac_tests", "ui::tests", "tools::panel::tests"):
            alone(f"viewer::{what}::to_look_at", viewer, DFV_LOOK=folder)
        data = io.BytesIO()
        with tarfile.open(fileobj=data, mode="w:gz") as tar:
            tar.add(folder, "pictures")
        group("pictures", "PICTURES\n" + base64.encodebytes(data.getvalue()).decode() + "THE END")
    for fault in faults:
        print("::error::" + fault)
    return bool(faults)


if __name__ == "__main__":
    sys.exit(main())
