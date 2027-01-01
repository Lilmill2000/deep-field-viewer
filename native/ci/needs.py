"""What a program asks of its system (PHASE6_DESIGN 7.1): only libraries that
every system has, and none newer than the oldest it is to run on.

    python3 native/ci/needs.py [PROGRAM...] [--glibc 2.28 --gcc 8.0.0]

Without programs: the test programs of run_tests.py. On a Mac also the libraries
that are linked in: each names the macOS it was built for ("minos").
"""
import argparse
import glob
import json
import os
import re
import subprocess
import sys

NATIVE = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
# On every glibc system (libgcc_s, the unwinder, is part of the smallest).
LINUX = re.compile(r"(lib(c|m|dl|rt|pthread)\.so\.\d|libgcc_s\.so\.1|ld-linux-\S+\.so\.\d)$")
MAC = re.compile(r"(/usr/lib/lib(System\.B|c\+\+\.1|objc\.A|iconv\.2)\.dylib|/System/Library/Frameworks/\w+\.framework/\S+)$")


def ask(*args):
    return subprocess.run(args, capture_output=True, text=True, check=True).stdout


def numbers(version):
    return [int(n) for n in version.split(".")]


def newest(versions):
    return max(set(versions), key=numbers, default=None)


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("programs", nargs="*")
    parser.add_argument("--glibc")
    parser.add_argument("--gcc")
    parser.add_argument("--macos", default=os.environ.get("MACOSX_DEPLOYMENT_TARGET") or "11.0")
    a = parser.parse_args()
    programs, faults = a.programs, []
    if not programs:
        with open(os.path.join(NATIVE, "target", "quick", "tests.json"), encoding="utf-8") as fh:
            programs = [os.path.join(NATIVE, t["program"]) for t in json.load(fh)["tests"]]
    seen = set()
    for f in programs:
        if sys.platform == "darwin":
            libraries = re.findall(r"^\t(\S+) \(", ask("otool", "-L", f), re.M)
            # (minos: LC_BUILD_VERSION; version: the older LC_VERSION_MIN_MACOSX.)
            most = {"macOS": newest(re.findall(r"^\s*minos (\S+)$", ask("otool", "-l", f), re.M))}
            allowed, limits = MAC, {"macOS": a.macos}
        else:
            libraries = re.findall(r"^\s*NEEDED\s+(\S+)", ask("objdump", "-p", f), re.M)
            symbols = ask("objdump", "-T", f)
            most = {k: newest(re.findall(rf"\b{k}_([0-9.]+)\b", symbols)) for k in ("GLIBC", "GCC", "GLIBCXX", "CXXABI")}
            allowed, limits = LINUX, {"GLIBC": a.glibc, "GCC": a.gcc}
        said = f"{' '.join(libraries)}; at most " + ", ".join(f"{k} {v}" for k, v in most.items() if v)
        if a.programs or said not in seen:
            print(f"{os.path.basename(f)}: {said}")
        seen.add(said)
        faults += [f"{f}: not every system has {name}" for name in libraries if not allowed.match(name)]
        faults += [f"{f}: needs {k} {most[k]}, newer than {limit}" for k, limit in limits.items()
                   if limit and most[k] and numbers(most[k]) > numbers(limit)]
        if not libraries or not any(most.values()):
            faults.append(f"{f}: its needs could not be read")
    if sys.platform == "darwin":
        archives = glob.glob(os.path.join(NATIVE, "third_party", "out", "**", "lib", "*.a"), recursive=True)
        archives += glob.glob(os.path.join(NATIVE, "target", "**", "libturbojpeg.a"), recursive=True)
        for f in archives:
            built_for = newest(re.findall(r"^\s*minos (\S+)$", ask("otool", "-l", f), re.M))
            if built_for and numbers(built_for) > numbers(a.macos):
                faults.append(f"{f}: built for macOS {built_for}, newer than {a.macos}")
        print(f"{len(archives)} libraries linked in: none may ask for more than macOS {a.macos}")
        if not archives:
            faults.append("the libraries that are linked in were not found")
    for fault in faults:
        print("::error::" + fault)
    return 1 if faults or not programs else 0


if __name__ == "__main__":
    sys.exit(main())
