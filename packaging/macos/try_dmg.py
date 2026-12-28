"""Tries the finished .dmg on a Mac of GitHub's (package-macos.yml, P6-R4):

    python3 packaging/macos/try_dmg.py DMG

From the mounted disk, copied nowhere, the app says its version and its formats and converts a picture there and back. Copied
into Applications, as the .dmg asks, Launch Services offers it for a file of every ending of Info.plist's and hasn't made it
the default for any that another program had; opened with a picture as Finder does it, its window shows that. Then all of it
is taken back.

What Launch Services knows of this Mac is changed for that, so it runs on GitHub's machines only.
"""
import json
import os
import plistlib
import re
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
import check_package  # noqa: E402
import filetypes  # noqa: E402

LSREGISTER = "/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister"
# Asked in Swift, which GitHub's Macs have:
# {file: [default program or "", all that open it...]}. By file, as Finder asks: the app claims endings, not types.
# (macOS 12 and later.)
ASK = """
import AppKit
var told: [String: [String]] = [:]
for file in CommandLine.arguments.dropFirst() {
    let url = URL(fileURLWithPath: file)
    let first = NSWorkspace.shared.urlForApplication(toOpen: url)?.path ?? ""
    told[file] = [first] + NSWorkspace.shared.urlsForApplications(toOpen: url).map { $0.path }
}
print(String(data: try! JSONSerialization.data(withJSONObject: told), encoding: .utf8)!)
"""


def offered(endings, folder):
    """{ending: (default program or "", all that open such a file)}"""
    ask = folder / "ask.swift"
    ask.write_text(ASK, encoding="utf-8")
    files = {str(folder / f"file.{e}"): e for e in endings}
    for f in files:
        Path(f).write_bytes(b"\0")
    # The app is built for macOS 11, the question needs 12: it's compiled for the Mac it runs on.
    env = {k: v for k, v in os.environ.items() if k != "MACOSX_DEPLOYMENT_TARGET"}
    r = subprocess.run(["swift", str(ask), *files], capture_output=True, text=True, timeout=300, env=env)
    if r.returncode:
        raise SystemExit(f"Launch Services wasn't to be asked: {r.stderr}")
    real = os.path.realpath
    return {files[f]: (first and real(first), [real(p) for p in every]) for f, (first, *every) in json.loads(r.stdout).items()}


def shows(app, program, folder):
    """Opened by Launch Services with a picture: the trace tells when it was painted (DFV_TRACE, viewer/trace.rs)."""
    trace = folder / "trace.jsonl"
    subprocess.run(["open", "-n", "-a", str(app), "--env", f"DFV_TRACE={trace}", str(folder / "a.png")], check=True)
    try:
        for _ in range(300):
            if trace.exists() and any(re.search(r'"file":"[^"]*a\.png".*"error":null.*"first_paint_done":\d', line) for line in open(trace, encoding="utf-8")):
                return print("opened with a picture as Finder does it, its window shows it")
            time.sleep(0.2)
        check_package.must(False, f"no picture in its window after 60 s: {trace.read_text() if trace.exists() else 'no trace'}")
    finally:
        subprocess.run(["pkill", "-f", str(program)])
        time.sleep(1)


def main():
    dmg = Path(sys.argv[1]).resolve()
    if os.environ.get("GITHUB_ACTIONS") != "true" or os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted":
        sys.exit("This tells Launch Services of the app: on GitHub's own machines only.")
    must = check_package.must
    with tempfile.TemporaryDirectory(prefix="dfv-try-") as tmp:
        place = Path(tmp).resolve() / "mounted"
        subprocess.run(["hdiutil", "attach", "-quiet", "-nobrowse", "-readonly", "-mountpoint", str(place), str(dmg)], check=True)
        app, copy = place / f"{filetypes.NAME}.app", Path("/Applications") / f"{filetypes.NAME}.app"
        if copy.exists():
            sys.exit(f"{copy} is there already")
        try:
            program = app / "Contents" / "MacOS" / filetypes.NAME
            check_package.convert(program, filetypes.version(), Path(tmp))
            opens = {e[1:] for k in filetypes.kinds(program) for e in k["extensions"]}
            types = plistlib.loads((app / "Contents" / "Info.plist").read_bytes())["CFBundleDocumentTypes"]
            endings = [e for t in types for e in t["CFBundleTypeExtensions"]]
            must(set(endings) == opens, f"`formats` and Info.plist differ by {sorted(set(endings) ^ opens)}")
            print(f"--version, formats and convert from the .dmg on {os.uname().machine}; {len(endings)} endings in Info.plist")

            # (Asked before the copy is there: macOS may learn of it by itself.)
            before = offered(endings, Path(tmp).resolve())
            subprocess.run(["ditto", str(app), str(copy)], check=True)
            subprocess.run([LSREGISTER, "-f", str(copy)], check=True)
            # (It learns of an app on a thread of its own.)
            for wait in (0, 5, 20):
                time.sleep(wait)
                after = offered(endings, Path(tmp).resolve())
                lacks = [e for e in endings if str(copy) not in after[e][1]]
                if not lacks:
                    break
            must(not lacks, f"Launch Services doesn't offer the app for {len(lacks)}: {lacks}; for a PNG it has {after['png']}")
            taken = [e for e in endings if before[e][0] and after[e][0] != before[e][0]]
            must(not taken, "another default than before for " + ", ".join(f"{e} ({before[e][0]}, now {after[e][0]})" for e in taken))
            alone = [e for e in endings if after[e][0] == str(copy)]
            print(f"offered for {len(endings) - len(lacks)} of {len(endings)} endings; {len(alone)} that nothing else opens: {' '.join(alone)}")
            shows(copy, copy / "Contents" / "MacOS" / filetypes.NAME, Path(tmp).resolve())
        finally:
            if copy.exists():
                subprocess.run([LSREGISTER, "-u", str(copy)])
                shutil.rmtree(copy)
            subprocess.run(["hdiutil", "detach", "-quiet", "-force", str(place)], check=True)
    if check_package.faults:
        sys.exit("FAILED:\n- " + "\n- ".join(check_package.faults))


if __name__ == "__main__":
    main()
