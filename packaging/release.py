"""What stands before a release, and what it is made of (P6-R8); .github/workflows/release.yml runs both.

    python packaging/release.py may [REF]                 say everything that forbids a release (exit code 1), or that nothing does
    python packaging/release.py collect ARTIFACTS OUT     the packages of every system from the workflows' artifacts, with
                                                          their SHA-256 sums and the words of the download page, in OUT

`may` refuses while
- REF (GitHub's `refs/tags/v2.0.0`) isn't the tag of the version in native/dfv_app/Cargo.toml (not asked without REF),
- a blank is left in the README (`TODO(release)`),
- an action that the release runs is named by a tag, which can be moved, and not by its commit,
- `notices.py --check --release` fails: a licence is missing or a question about one is open,
- `test_deps.py` fails with DFV_RELEASE=1: a crate is younger than the 14 days of PHASE6_DESIGN 0.6, say.
The last two want what the program is built from: the crates in cargo's store, the archives in native/third_party/src and
Rust's libraries for every system. RUSTUP_TOOLCHAIN names the Rust, if it isn't the usual one.

`collect` wants one folder for each artifact, as actions/download-artifact makes them, and in each the packages of
this version and nothing else. It uploads nothing. Python 3.11's standard library alone, on any system.
"""
import argparse
import hashlib
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import filetypes  # noqa: E402
import unix  # noqa: E402

REPO = filetypes.REPO
BLANK = "TODO(release)"
SUMS = "SHA256SUMS.txt"
NOTES = "notes.md"
RUST = os.environ.get("RUSTUP_TOOLCHAIN")
ASKED = {
    "native/third_party/notices.py --check --release":
        [sys.executable, "native/third_party/notices.py", "--check", "--release", *(["--toolchain", RUST] if RUST else [])],
    "bench/tests/test_deps.py with DFV_RELEASE=1": [sys.executable, "bench/tests/test_deps.py"],
}
PAGE = """| Your system | File |
|---|---|
| Windows 10 or 11 | `{setup}` (installs for you alone), or `{portable}` (unpack and run) |
| Windows 11 on Arm | the same `{setup}`, which installs the program for Arm there, or `{portable-arm64}` (unpack and run) |
| macOS 11 or later, Intel and Apple silicon | `{dmg}` |
| Linux, x86-64 | `{appimage-x64}` (one file), or `{tar-x64}` (unpack and run) |
| Linux, 64-bit Arm | `{appimage-arm64}` (one file), or `{tar-arm64}` (unpack and run) |

- **Windows:** if it says "Windows protected your PC", click **More info**, then **Run anyway**.
- **macOS:** if it says that Apple could not check the app, open **System Settings > Privacy & Security** and click **Open Anyway**.
- **Linux:** the AppImage needs FUSE. If it says "Cannot mount AppImage", take the `.tar.gz`, or start the AppImage with `--appimage-extract-and-run`.
- `{sums}` has the SHA-256 sum of each file (`sha256sum -c --ignore-missing {sums}`).

What it does, its formats and its limits: [README](https://github.com/Lilmill2000/deep-field-viewer/blob/v{version}/README.md).
"""


def packages(version):
    """{artifact: {what: the package's file name}}."""
    names = unix.names(version)
    windows = {"setup": "Setup.exe", "portable": "Portable.zip", "portable-arm64": "Portable-arm64.zip"}
    return {"windows-package": {k: f"DeepFieldViewer-{version}-{end}" for k, end in windows.items()},
            **{f"linux-package-{a}": {k: names[k] for k in (f"tar-{a}", f"appimage-{a}")} for a in ("x64", "arm64")},
            "macos-package": {"dmg": names["dmg"]}}


def movable(start=".github/workflows/release.yml", repo=REPO):
    """The actions named by anything but a commit, in `start` and in all of the repository's own that it calls: [(file, action)]."""
    found, seen, left = [], set(), [start]
    while left:
        file = left.pop()
        if file in seen:
            continue
        seen.add(file)
        for used in re.findall(r"^[ \t-]*uses:[ \t]*([^\s#]+)", (repo / file).read_text(encoding="utf-8"), re.M):
            used = used.strip("\"'")
            if used.startswith("./"):
                left.append(used[2:] if used.endswith((".yml", ".yaml")) else f"{used[2:].rstrip('/')}/action.yml")
            elif not re.search(r"@(sha256:[0-9a-f]{64}|[0-9a-f]{40})$", used) and (file, used) not in found:
                found.append((file, used))
    return sorted(found)


def refusals(version, readme, ref=None, asked=ASKED, loose=()):
    """Everything that forbids a release, in words."""
    why = []
    if ref is not None and ref != f"refs/tags/v{version}":
        why.append(f"started on {ref}, and the program's version is {version}: start it on the tag v{version}")
    why += [f"README.md, line {n}, is a blank: {line.strip()}" for n, line in enumerate(readme.splitlines(), 1) if BLANK in line]
    why += [f"{file} names {used} by something that can be moved: name its commit" for file, used in loose]
    for what, command in asked.items():
        r = subprocess.run(command, cwd=REPO, env={**os.environ, "DFV_RELEASE": "1", "PYTHONUTF8": "1"}, stdin=subprocess.DEVNULL,
                           stdout=subprocess.PIPE, stderr=subprocess.STDOUT, encoding="utf-8", errors="replace")
        if r.returncode:
            why.append(f"{what} fails:\n" + "\n".join("    " + line for line in r.stdout.strip().splitlines()[-40:]))
    return why


def collect(version, artifacts, out):
    """The packages in `out`, or SystemExit with what is wrong and nothing made."""
    wanted, wrong = packages(version), []
    there = {f.name for f in artifacts.iterdir()} if artifacts.is_dir() else set()
    if there != set(wanted):
        wrong.append(f"the artifacts are {sorted(there)}, not {sorted(wanted)}")
    for artifact in sorted(there & set(wanted)):
        files = {f.relative_to(artifacts / artifact).as_posix(): f for f in (artifacts / artifact).rglob("*")}
        if set(files) != set(wanted[artifact].values()):
            wrong.append(f"{artifact} holds {sorted(files)}, not {sorted(wanted[artifact].values())}")
        wrong += [f"{artifact}: {name} is empty or no file" for name, f in files.items() if not f.is_file() or not f.stat().st_size]
    if out.exists():
        wrong.append(f"{out} is there already")
    if wrong:
        raise SystemExit("No release: " + "; ".join(wrong))
    out.mkdir(parents=True)
    names = {k: n for w in wanted.values() for k, n in w.items()}
    for artifact, w in wanted.items():
        for name in w.values():
            shutil.copyfile(artifacts / artifact / name, out / name)
    sums = []
    for name in sorted(names.values()):
        with open(out / name, "rb") as f:
            sums.append(f"{hashlib.file_digest(f, 'sha256').hexdigest()}  {name}\n")
    (out / SUMS).write_bytes("".join(sums).encode())
    return names


def main():
    ap = argparse.ArgumentParser(description="What stands before a release, and what it is made of.")
    what = ap.add_subparsers(dest="what", required=True)
    what.add_parser("may").add_argument("ref", nargs="?")
    p = what.add_parser("collect")
    p.add_argument("artifacts", type=Path)
    p.add_argument("out", type=Path)
    a = ap.parse_args()
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8", errors="backslashreplace")
    version = filetypes.version()
    if a.what == "may":
        why = refusals(version, (REPO / "README.md").read_text(encoding="utf-8"), a.ref, loose=movable())
        for w in why:
            print(f"- {w}")
        print(f"No release: {len(why)} thing{'s' * (len(why) != 1)} to settle first." if why else f"Nothing forbids a release of {version}.")
        sys.exit(1 if why else 0)
    names = collect(version, a.artifacts, a.out)
    # (Beside the folder: it is the page's text, not a download.)
    page = a.out.with_name(NOTES)
    page.write_bytes(PAGE.format(version=version, sums=SUMS, **names).encode())
    print((a.out / SUMS).read_text(encoding="utf-8") + f"{len(names)} packages in {a.out}, the page's text in {page}")


if __name__ == "__main__":
    main()
