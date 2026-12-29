"""Install, update and uninstall the Windows package (P6-R2). ON GITHUB'S MACHINES ONLY: it changes
the user's registry and folders, and opens the program's window. Anywhere else it stops at once.

    python packaging/windows/test_setup.py install SETUP.exe
        a silent install: the files and nothing else, both programs run, a picture is converted from
        cmd and PowerShell, "Open with" has an entry for every extension that opens, and one opens a
        picture; after uninstalling nothing is left
    python packaging/windows/test_setup.py update SETUP.exe --old DeepFieldViewer-1.1.0-Setup.exe
        the published 1.1.0, then this one over it while 1.1.0 shows a picture: it is closed, Python is
        gone, the program is the new one, what the user had chosen and set is there. Then this one over
        itself, with the new viewer open. The old entries open a picture; uninstalled as above

What is looked at in the registry is asked for through `Registry`, so that
tests_native/test_packages.py can try it on what installer.iss would write, without an install.
"""
import argparse
import json
import os
import re
import subprocess
import sys
import tempfile
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import check_package  # noqa: E402
import filetypes  # noqa: E402

NAME = filetypes.NAME
EXE, COM = check_package.PROGRAMS
KEY = rf"Software\Classes\Applications\{EXE}"
SETTINGS = r"Software\DeepFieldViewer"
# What an install may write to, and what of it Windows writes by itself.
WATCHED = (r"Software\Classes", r"Software\RegisteredApplications", SETTINGS, r"Software\Microsoft\Windows\CurrentVersion\Uninstall")
WINDOWS_OWN = (r"Software\Classes\Local Settings",)
# Windows' own list of all programs, which a new account doesn't have before its first one: empty, it may stay.
SHARED = {(WATCHED[3], None)}


class Registry:
    """The user's part of the registry, read only."""

    def values(self, key):
        """{name: value} of a key, '' for its default value; None if there is no such key."""
        import winreg
        try:
            with winreg.OpenKey(winreg.HKEY_CURRENT_USER, key) as k:
                return {n: v for n, v, _ in (winreg.EnumValue(k, i) for i in range(winreg.QueryInfoKey(k)[1]))}
        except FileNotFoundError:
            return None

    def keys(self, key):
        import winreg
        try:
            with winreg.OpenKey(winreg.HKEY_CURRENT_USER, key) as k:
                return [winreg.EnumKey(k, i) for i in range(winreg.QueryInfoKey(k)[0])]
        except FileNotFoundError:
            return []

    def everything(self):
        """{(key, name)} of all that WATCHED holds; (key, None) for each key."""
        found, todo = set(), list(WATCHED)
        while todo:
            key = todo.pop()
            values = self.values(key)
            if values is None or key.startswith(WINDOWS_OWN):
                continue
            found |= {(key, None), *((key, n) for n in values)}
            todo += [f"{key}\\{sub}" for sub in self.keys(key)]
        return found


def entries(registry, app, kinds):
    """What is wrong with "Open with" and "Default apps" for these kinds, and the program at `app`."""
    wrong = []

    def want(key, name, value):
        there = registry.values(key)
        if there is None or there.get(name) != value:
            wrong.append(f"{key} [{name}] is {None if there is None else there.get(name)!r}, not {value!r}")
    command = f'"{app}" "%1"'
    want(KEY, "FriendlyAppName", NAME)
    want(rf"{KEY}\shell\open\command", "", command)
    want(r"Software\RegisteredApplications", NAME, rf"{KEY}\Capabilities")
    want(rf"{KEY}\Capabilities", "ApplicationName", NAME)
    exts = set()
    for k in kinds:
        own = f"DeepFieldViewer.{k['kind']}"
        want(rf"Software\Classes\{own}", "", filetypes.called(k))
        want(rf"Software\Classes\{own}\shell\open\command", "", command)
        for e in k["extensions"]:
            exts.add(e)
            want(rf"{KEY}\SupportedTypes", e, "")
            want(rf"{KEY}\Capabilities\FileAssociations", e, own)
            if registry.values(rf"Software\Classes\{e}\OpenWithList\{EXE}") is None:
                wrong.append(f"{e} has no entry under OpenWithList")
    for part in ("SupportedTypes", r"Capabilities\FileAssociations"):
        more = set(registry.values(rf"{KEY}\{part}") or ()) - exts
        if more:
            wrong.append(f"{part} has {sorted(more)}, which the program doesn't open")
    return wrong


def must(ok, why):
    if not ok:
        sys.exit(f"FAILED: {why}")


def run(*args, **kw):
    return subprocess.run([str(a) for a in args], timeout=600, **kw)


def silent(program, *args):
    r = run(program, "/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART", *args)
    must(r.returncode == 0, f"{Path(program).name} ended with {r.returncode}")


def folders():
    """Every file and folder where an install puts some."""
    start = Path(os.environ["APPDATA"]) / r"Microsoft\Windows\Start Menu\Programs"
    local = Path(os.environ["LOCALAPPDATA"])
    here = [*(local / "Programs").rglob("*"), *start.rglob("*"), *(Path.home() / "Desktop").glob("*"), *local.glob("DeepFieldViewer*")]
    return {str(p) for p in here}


def ppm(path):
    path.write_bytes(b"P6\n320 200\n255\n" + bytes((x * 3 + c * 70) % 256 for y in range(200) for x in range(320) for c in range(3)))
    return path


def convert(app, tmp):
    """From cmd and from PowerShell, by the name without its ending: that is the console helper."""
    typed = app.with_suffix("")
    source = ppm(tmp / "a.ppm")
    for name, args in (("cmd", ["cmd", "/d", "/c", f'""{typed}" convert "{source}" "{tmp / "cmd.png"}""']),
                       ("PowerShell", ["powershell", "-NoProfile", "-Command",
                                       f"& '{typed}' convert '{source}' '{tmp / 'PowerShell.png'}'; exit $LASTEXITCODE"])):
        # (As one text for cmd, whose quotes are not those of other programs.)
        r = subprocess.run(" ".join(args) if name == "cmd" else args, timeout=120, capture_output=True, text=True)
        must(r.returncode == 0, f"{name}: convert ended with {r.returncode}: {r.stdout}{r.stderr}")
        must((tmp / f"{name}.png").read_bytes()[:8] == b"\x89PNG\r\n\x1a\n", f"{name}: no PNG")
    r = run(app.with_suffix(".com"), "convert", tmp / "nothing.png", tmp / "x.png", capture_output=True)
    must(r.returncode != 0, "converting a file that isn't there ended with 0")
    print("converts from cmd and PowerShell, and tells an error")


def shown(command, tmp, trace=None):
    """(process, window) of an entry's command, given a picture, once its window has the picture's name
    and `trace`, if it writes one, tells of the picture."""
    import ctypes
    from ctypes import wintypes as W
    u32 = ctypes.WinDLL("user32")
    u32.GetWindowTextW.argtypes = [W.HWND, W.LPWSTR, ctypes.c_int]
    callback = ctypes.WINFUNCTYPE(W.BOOL, W.HWND, W.LPARAM)
    picture = ppm(tmp / "opened by its entry.ppm")
    env = {**os.environ, **({"DFV_TRACE": str(trace)} if trace else {})}
    p = subprocess.Popen(command.replace("%1", str(picture)), env=env)
    title, until = f"{picture.name} \u2013 {NAME}", time.time() + 60
    windows = []

    def look(hwnd, _):
        text = ctypes.create_unicode_buffer(300)
        u32.GetWindowTextW(hwnd, text, 300)
        if text.value == title:
            windows.append(hwnd)
        return True
    try:
        # (A line of the trace: a picture is on the screen.)
        while time.time() < until and not (windows and (not trace or trace.is_file() and picture.name in trace.read_text(encoding="utf-8"))):
            must(p.poll() is None, f"the entry's program ended with {p.returncode}")
            windows.clear()
            u32.EnumWindows(callback(look), 0)
            time.sleep(0.2)
        must(windows, f"no window called {title!r}")
    except BaseException:
        p.kill()
        raise
    return p, windows[0]


def opens(command, tmp):
    """The entry's command, given a picture, shows it; then the window is closed."""
    import ctypes
    from ctypes import wintypes as W
    trace = tmp / "trace.jsonl"
    trace.unlink(missing_ok=True)
    p, window = shown(command, tmp, trace)
    try:
        must(trace.is_file(), "the window showed no picture")
        first = json.loads(trace.read_text(encoding="utf-8").splitlines()[0])
        must(not first.get("error"), f"the picture was not shown: {first}")
        post = ctypes.WinDLL("user32").PostMessageW
        post.argtypes = [W.HWND, W.UINT, W.WPARAM, W.LPARAM]
        post(window, 0x0010, 0, 0)       # WM_CLOSE
        must(p.wait(30) == 0, f"closed, it ended with {p.returncode}")
    finally:
        if p.poll() is None:
            p.kill()
    print("its entry opens a picture")


def install_over_open(setup, command, app, tmp):
    """The installer while the installed viewer shows a picture: it closes the viewer and puts every
    file in place (CloseApplications, for a file in use can be neither replaced nor deleted)."""
    long_ago = 1_000_000_000
    os.utime(app, (long_ago, long_ago))          # (Setup gives a file the time it was built)
    p, _ = shown(command, tmp)
    try:
        silent(setup)            # (No tasks named: those chosen before stay chosen.)
        try:
            p.wait(30)
        except subprocess.TimeoutExpired:
            must(False, "the viewer that was open is still running after the install")
    finally:
        if p.poll() is None:
            p.kill()
    must(app.stat().st_mtime != long_ago, f"{app.name} was open and wasn't replaced")
    must(not (app.parent / "_internal").exists(), "_internal is still there")
    installed(app, filetypes.version())


def installed(app, version):
    """The program's folder after an install."""
    there = {p.relative_to(app.parent).as_posix() for p in app.parent.rglob("*")}
    must(there == {*check_package.FILES, "unins000.exe", "unins000.dat"}, f"installed: {sorted(there)}")
    size = sum(p.stat().st_size for p in app.parent.rglob("*"))
    # (The limit is for the program's own files, as in check_package.py: the uninstaller is Inno Setup's.)
    own = sum(app.with_name(n).stat().st_size for n in check_package.FILES)
    must(own <= check_package.LIMIT, f"installed its own files take {own:,} bytes")
    for name in check_package.PROGRAMS:
        must(check_package.version_of(app.with_name(name))[1] == version, f"{name} is of another version")
    print(f"installed: {len(there)} files, {size:,} bytes ({size / 1048576:.1f} MB)")



def not_ours(new):
    """Of what is new in the registry, what Windows wrote for an app of its Store that it set up meanwhile
    (seen on GitHub's windows-2025, 2026-12-28 and 29), without what names DFV: the classes that hold one of
    its AppX names, and what lies under a package's full name (Name_1.2.3.4_x64__publisher; DFV is no package)."""
    package = re.compile(r"\\[\w.-]+_\d+(\.\d+){3}_\w*_[\w.-]*_[a-z0-9]{13}(\\|$)", re.I)
    of = lambda key: "\\".join(key.split("\\")[:3]) if key.startswith(WATCHED[0] + "\\") else None
    text = lambda entry: f"{entry[0]}\\{entry[1] or ''}"
    stores = {of(e[0]) for e in new if re.search(r"\\AppX[a-z0-9]{32}(\\|$)", text(e))} - {None}
    theirs = {e for e in new if of(e[0]) in stores or package.search(e[0])}
    # (And the new keys above a package's, which hold nothing else.)
    above = {e for e in new if e[1] is None and any(k.startswith(e[0] + "\\") for k, _ in theirs)
             and all(o in theirs or o == e or (o[1] is None and any(k.startswith(o[0] + "\\") for k, _ in theirs))
                     for o in new if o[0] == e[0] or o[0].startswith(e[0] + "\\"))}
    return {e for e in theirs | above if not re.search("deep.?field|dfv", text(e), re.I)}


def uninstall(app, registry, before, files_before):
    silent(app.parent / "unins000.exe")
    until = time.time() + 60          # (its last part goes on by itself)
    while app.parent.exists() and time.time() < until:
        time.sleep(0.5)
    new = registry.everything() - before - SHARED
    if stores := not_ours(new):
        print(f"{len(stores)} new entries of an app of Windows' Store are not looked at")
    left = [f"{k} [{n}]" if n is not None else k for k, n in sorted(new - stores, key=str)]
    must(not left, f"left in the registry: {left[:20]}")
    left = sorted(folders() - files_before)
    must(not left, f"left on the disk: {left[:20]}")
    print("uninstalled: nothing is left")


def main():
    ap = argparse.ArgumentParser(description="Install, update and uninstall the Windows package, on GitHub's machines only.")
    ap.add_argument("what", choices=("install", "update"))
    ap.add_argument("setup", type=Path)
    ap.add_argument("--old", type=Path)
    a = ap.parse_args()
    if os.environ.get("GITHUB_ACTIONS") != "true" or os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted":
        sys.exit("This installs and uninstalls Deep Field Viewer: on GitHub's own machines only.")
    app = Path(os.environ["LOCALAPPDATA"]) / "Programs" / NAME / EXE
    must(not app.parent.exists(), f"{app.parent} is there already")
    registry, version = Registry(), filetypes.version()
    before, files_before = registry.everything(), folders()
    with tempfile.TemporaryDirectory(prefix="dfv setup ") as folder:
        tmp = Path(folder)
        old_entry = None
        if a.what == "update":
            silent(a.old, "/CURRENTUSER", "/TASKS=openwith")
            must((app.parent / "_internal").is_dir() and check_package.version_of(app)[1] == "1.1.0", "that was not 1.1.0")
            old_entry = registry.values(rf"{KEY}\shell\open\command")[""]
            old_types = set(registry.values(rf"{KEY}\SupportedTypes"))
            # What the user had: 1.1.0's settings, the native one's, a program chosen by "Always".
            import winreg
            with winreg.CreateKey(winreg.HKEY_CURRENT_USER, SETTINGS) as k:
                winreg.SetValueEx(k, "a test of the update", 0, winreg.REG_SZ, "kept")
            ini = Path(os.environ["LOCALAPPDATA"]) / "DeepFieldViewer" / "window.ini"
            ini.parent.mkdir(exist_ok=True)
            ini.write_text("a test of the update", encoding="utf-8")
            install_over_open(a.setup, old_entry, app, tmp)
            must((registry.values(SETTINGS) or {}).get("a test of the update") == "kept", "1.1.0's settings are gone")
            must(ini.read_text(encoding="utf-8") == "a test of the update", "window.ini is gone")
            ini.unlink()
            must(registry.values(rf"{KEY}\shell\open\command")[""] == old_entry, "the entry is another one")
            lost = old_types - set(registry.values(rf"{KEY}\SupportedTypes"))
            must(not lost, f"no longer offered for {sorted(lost)}")
            print("updated from 1.1.0 while it was open: settings and entries kept")
            install_over_open(a.setup, old_entry, app, tmp)
            print("installed over itself while it was open")
        else:
            silent(a.setup, "/CURRENTUSER", "/TASKS=openwith")
        installed(app, version)
        wrong = entries(registry, app, filetypes.kinds(app))
        must(not wrong, f"{len(wrong)} entries, such as {wrong[:5]}")
        print('"Open with" and "Default apps" have every kind that opens')
        convert(app, tmp)
        opens(old_entry or registry.values(rf"{KEY}\shell\open\command")[""], tmp)
        uninstall(app, registry, before, files_before)


if __name__ == "__main__":
    main()
