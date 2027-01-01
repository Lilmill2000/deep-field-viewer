"""The fixtures on other machines (PHASE6_DESIGN 7.2, P6-S5).

make.py and make_export.py write 1 GB: pictures, and what the Python program
makes of them on Windows. They are too much for the repository, so a Windows
runner of GitHub's makes them again with the same wheels (requirements.txt), and
this script holds what it made against values.txt, which was written where the
fixtures were first made: a SHA-256 for every file, those with Python's pixels
included. The other runners get the files from that one, so what the tests
compare with there is what they compare with here, pixel for pixel.

    python native\\dfv_engine\\tests\\fixtures\\fixture_values.py record
        after make.py and make_export.py: writes values.txt anew
    python native\\dfv_engine\\tests\\fixtures\\fixture_values.py keep NAME...
        puts these into kept.tar.xz beside this script, for what a runner makes
        otherwise ("check" names them); `keep` alone takes out what is no longer right

On the runners (.github/workflows/native.yml):

    check       where they were made: puts the kept ones in place, and stops when
                any file isn't the recorded one
    send        before they go to the other runners: takes out what is Windows' own
    arrived     where they went: on Windows puts that back, on other systems
                says what is left out; stops when any other file is missing

Windows' own are two colour profiles (NOT_OURS) and a picture that holds one
(HOLDS). They are in values.txt, but never in the repository nor among what one
runner sends to another: each Windows reads its own. DFV_FIXTURES names another
folder than native/target/fixtures.
"""
import argparse
import hashlib
import io
import json
import os
import re
import sys
import tarfile
from concurrent.futures import ThreadPoolExecutor

HERE = os.path.dirname(os.path.abspath(__file__))
FIXTURES = os.path.abspath(os.environ.get("DFV_FIXTURES") or os.path.join(HERE, "..", "..", "..", "target", "fixtures"))
VALUES = os.path.join(HERE, "values.txt")
KEPT = os.path.join(HERE, "kept.tar.xz")

# Files that are Windows' own, and the names they have there.
SRGB, SWOP = "sRGB Color Space Profile.icm", "RSWOP.icm"
NOT_OURS = {
    "colour/windows_srgb.icc": SRGB,
    "colour/windows_swop.icc": SWOP,
    "colour/ink_windows_swop.icc": SWOP,
    "export/profiles/windows_srgb.icc": SRGB,
    "export/profiles/windows_swop.icc": SWOP,
}
# Ours, with one of them inside (sent with zeros in its place).
HOLDS = {"colour_windows_srgb.jpg": SRGB}
WINDOWS = NOT_OURS | HOLDS


def path(name):
    return os.path.join(FIXTURES, *name.split("/"))


def read(name):
    with open(path(name), "rb") as fh:
        return fh.read()


def write(name, data):
    with open(path(name), "wb") as fh:
        fh.write(data)


def windows_own(profile):
    """The profile as this Windows has it; None on other systems."""
    try:
        with open(os.path.join(os.environ.get("SystemRoot", ""), "System32", "spool", "drivers", "color", profile), "rb") as fh:
            return fh.read()
    except OSError:
        return None


def there():
    """Every file of the fixtures, by its name with `/`."""
    return sorted(os.path.relpath(os.path.join(root, f), FIXTURES).replace(os.sep, "/")
                  for root, _, files in os.walk(FIXTURES) for f in files)


def digest(data):
    # (Half of it: enough to tell one file from another.)
    return hashlib.sha256(data).hexdigest()[:32]


def digests(names):
    with ThreadPoolExecutor(8) as pool:
        return dict(zip(names, pool.map(lambda n: digest(read(n)), names)))


def recorded():
    with open(VALUES, encoding="utf-8") as fh:
        lines = [line.rstrip("\n") for line in fh if not line.startswith("#")]
    return {name: value for value, name in (line.split(" ", 1) for line in lines)}


def wrong(values):
    """The recorded files that are missing here, and those that are others."""
    here = set(there())
    now = digests([n for n in values if n in here])
    return [n for n in values if n not in here], [n for n in now if now[n] != values[n]]


def record():
    names = there()
    # (`check` puts the kept index over the one just made: with new pictures it is an old one.)
    listed = {f["name"] for f in json.loads(read("index.json"))["fixtures"]}
    left = [n for n in names if "/" not in n and n.endswith(".expect.json") and n.removesuffix(".expect.json") not in listed]
    if left:
        raise SystemExit(f"index.json doesn't name {len(left)} of the pictures ({left[0]}): run make.py again, and record before check")
    parts = [own[len(own) // 2:][:200] for own in map(windows_own, (SRGB, SWOP)) if own]   # (nothing else holds these bytes)
    for name in names:
        if name not in WINDOWS and any(p in read(name) for p in parts):
            raise SystemExit(f"{name} holds a profile of Windows' own: name it in HOLDS")
    values = digests(names)
    with open(VALUES, "w", encoding="utf-8", newline="\n") as fh:
        fh.write("# Every fixture's SHA-256 (its first half), written by fixture_values.py record\n")
        fh.writelines(f"{values[n]} {n}\n" for n in names)
    print(f"{len(names)} files")
    return 0


def keep(names):
    values, now = recorded(), {}
    if os.path.exists(KEPT):
        with tarfile.open(KEPT) as tar:
            now = {m.name: tar.extractfile(m).read() for m in tar}
    for name in names:
        if name in WINDOWS:
            raise SystemExit(f"{name} is Windows' own and is not kept in the repository")
        now[name] = read(name)
    good = {n: d for n, d in now.items() if values.get(n) == digest(d)}
    with tarfile.open(KEPT, "w:xz", preset=9) as tar:
        # Like with like, so that they pack well.
        for name in sorted(good, key=lambda n: (n.rsplit(".", 1)[-1], n)):
            info = tarfile.TarInfo(name)
            info.size = len(good[name])
            tar.addfile(info, io.BytesIO(good[name]))
    print(f"kept.tar.xz: {len(good)} files, {os.path.getsize(KEPT):,} bytes; taken out: {len(now) - len(good)}")
    return 0


def check():
    values = recorded()
    missing, other = wrong(values)
    print(f"made here: {len(values) - len(missing) - len(other)} of {len(values)} files as recorded, "
          f"{len(other)} otherwise, {len(missing)} not at all")
    for name in missing + other:
        print(f"  {'missing' if name in missing else 'another'}: {name}")
    if os.path.exists(KEPT):
        with tarfile.open(KEPT) as tar:
            tar.extractall(FIXTURES, filter="data")
            print(f"put in place from kept.tar.xz: {len(tar.getnames())}")
    new = sorted(set(there()) - set(values))
    if "pages/index.json" not in wrong(values)[1]:
        # Named by what they hold, and by no line of the recorded index: another processor's
        # rounding of a picture whose recorded one was just put in place.
        for name in [n for n in new if re.fullmatch(r"pages/[0-9a-f]{16}\.(rgb|rich)", n)]:
            os.remove(path(name))
            new.remove(name)
            print(f"  not needed: {name}")
    for name in new:
        print(f"  not recorded: {name}")
    if new:
        print(f"::error::{len(new)} fixtures are not recorded: run `fixture_values.py record` where the others were made")
    missing, other = wrong(values)
    left = [n for n in missing + other if n not in WINDOWS]
    if left:
        print(f"::error::{len(left)} fixtures are not the recorded ones. Was make.py changed? Then run `fixture_values.py record` "
              f"where the others were made; if not, `fixture_values.py keep {' '.join(left)}`")
    elif missing or other:
        print(f"this Windows has other profiles: {', '.join(missing + other)}")
    return 1 if left or new else 0


def send():
    for name in NOT_OURS:
        if os.path.exists(path(name)):
            os.remove(path(name))
    for name, profile in HOLDS.items():
        own, data = windows_own(profile), read(name)
        if own is None or own not in data:
            raise SystemExit(f"{name}: Windows' {profile} is not found in it")
        write(name, data.replace(own, bytes(len(own))))
    print(f"taken out: {', '.join(WINDOWS)}")
    return 0


def arrived():
    values = recorded()
    for name, profile in WINDOWS.items():
        own = windows_own(profile)
        if own and name in HOLDS:
            write(name, read(name).replace(bytes(len(own)), own))
        elif own:
            os.makedirs(os.path.dirname(path(name)), exist_ok=True)
            write(name, own)
    for name in wrong(values)[1]:
        if name in WINDOWS:
            os.remove(path(name))
    missing, other = wrong(values)
    left = [n for n in missing + other if n not in WINDOWS]
    print(f"{len(values) - len(missing) - len(other)} of {len(values)} files as recorded; "
          f"left out, as only Windows has them: {', '.join(n for n in missing if n in WINDOWS) or 'none'}")
    if left:
        print(f"::error::missing or damaged: {' '.join(left)}")
    return 1 if left else 0


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("what", choices=("record", "keep", "check", "send", "arrived"))
    parser.add_argument("names", nargs="*")
    a = parser.parse_args()
    if a.what == "keep":
        return keep(a.names)
    return {"record": record, "check": check, "send": send, "arrived": arrived}[a.what]()


if __name__ == "__main__":
    sys.exit(main())
