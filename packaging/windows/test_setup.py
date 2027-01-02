"""Install, update and uninstall the Windows package (P6-R2). ON GITHUB'S MACHINES ONLY: it changes
the user's registry and folders, and opens the program's window. Anywhere else it stops at once.

    python packaging/windows/test_setup.py install SETUP.exe
        a silent install: the files and nothing else, both programs run, a picture is converted from
        cmd and PowerShell, "Open with" has an entry for every extension that opens, and one opens a
        picture, the Explorer gets a thumbnail of a type that Windows has none for, also of "all" and after "off"
        what it had, and silent updates leave that as it is, and other programs that have its files open; after
        uninstalling nothing is left, also when the program itself was gone before. Then the setup with its windows,
        answered as a person would, over the open viewer; and the install for everybody, over itself and gone again
    python packaging/windows/test_setup.py update SETUP.exe --old DeepFieldViewer-1.1.0-Setup.exe
        the published 1.1.0, then this one over it while 1.1.0 shows a picture: it is closed, Python is
        gone, the program is the new one, what the user had chosen and set is there. Then this one over
        itself, with the new viewer open. The old entries open a picture; uninstalled as above
        (1.1.0 is a program for x86-64: on Windows on Arm this is also the way from there to Arm's own)
    python packaging/windows/test_setup.py portable ZIP
        unpacked in a folder of its own its program is one for this PC and converts a picture; nothing is installed

Whatever is installed has to be the program for the PC it is installed on: the same installer puts
x86-64's on the one and Arm's on the other.

What is looked at in the registry is asked for through `Registry`, so that
tests_native/test_packages.py can try it on what installer.iss would write, without an install.
"""
import argparse
import faulthandler
import json
import os
import re
import subprocess
import sys
import tempfile
import time
import zipfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import check_package  # noqa: E402
import filetypes  # noqa: E402
import import_check  # noqa: E402  (check_package.py knows where it is)

NAME = filetypes.NAME
EXE, COM = check_package.PROGRAMS
KEY = rf"Software\Classes\Applications\{EXE}"
SETTINGS = r"Software\DeepFieldViewer"
RECORDS = r"Software\DeepFieldViewer.Thumbnails"
# What an install may write to, and what of it Windows writes by itself.
WATCHED = (r"Software\Classes", r"Software\RegisteredApplications", SETTINGS, r"Software\Microsoft\Windows\CurrentVersion\Uninstall", RECORDS)
WINDOWS_OWN = (r"Software\Classes\Local Settings",)
# Windows' own list of all programs, which a new account doesn't have before its first one: empty, it may stay.
SHARED = {(WATCHED[3], None)}


class Registry:
    """The user's part of the registry, read only, or everybody's."""

    def __init__(self, root=None):
        self.root = root

    def values(self, key):
        """{name: value} of a key, '' for its default value; None if there is no such key."""
        import winreg
        try:
            with winreg.OpenKey(self.root or winreg.HKEY_CURRENT_USER, key) as k:
                return {n: v for n, v, _ in (winreg.EnumValue(k, i) for i in range(winreg.QueryInfoKey(k)[1]))}
        except FileNotFoundError:
            return None

    def keys(self, key):
        import winreg
        try:
            with winreg.OpenKey(self.root or winreg.HKEY_CURRENT_USER, key) as k:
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


LOG = Path(tempfile.gettempdir()) / "dfv-setup.log"          # what the last install or uninstall says of itself


def must(ok, why):
    if not ok:
        if LOG.is_file():
            print("The last setup said:", LOG.read_text(encoding="utf-8-sig", errors="replace"), sep="\n")
        sys.exit(f"FAILED: {why}")


def run(*args, **kw):
    return subprocess.run([str(a) for a in args], timeout=600, **kw)


def silent(program, *args):
    LOG.unlink(missing_ok=True)
    r = run(program, "/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART", f"/LOG={LOG}", *args)
    must(r.returncode == 0, f"{Path(program).name} ended with {r.returncode}")


def folders():
    """Every file and folder where an install puts some."""
    start = Path(os.environ["APPDATA"]) / r"Microsoft\Windows\Start Menu\Programs"
    local = Path(os.environ["LOCALAPPDATA"])
    here = [*(local / "Programs").rglob("*"), *start.rglob("*"), *(Path.home() / "Desktop").glob("*"), *local.glob("DeepFieldViewer*"),
            *Path(os.environ["TEMP"]).glob("Deep Field Viewer*")]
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
    file in place (close.iss, for a file in use can be neither replaced nor deleted)."""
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
    print(*(line[26:] for line in LOG.read_text(encoding="utf-8-sig", errors="replace").splitlines() if "_internal: tried" in line), sep="\n")
    installed(app, filetypes.version())


# A script in a console window of its own, which reads the program (1) and converts a large picture (2, 3) with its helper (4),
# and says how that ended (5). (Others may delete what it has open, as with a virus scanner.)
SCRIPT = """
import ctypes, pathlib, subprocess, sys, time
program, picture, made, helper, said = sys.argv[1:]
ctypes.windll.kernel32.CreateFileW.restype = ctypes.c_void_p
held = ctypes.windll.kernel32.CreateFileW(ctypes.c_wchar_p(program), 0x80000000, 7, None, 3, 0, None)
converts = subprocess.Popen([helper, "convert", picture, made])
pathlib.Path(said + " begun").write_text(str(held))
pathlib.Path(said).write_text(str(converts.wait()))
time.sleep(600)
"""


def leaves_others_alone(setup, app, tmp):
    """A silent install over this one while another program only reads ours, and converts with it: our conversion is stopped, as
    its file is replaced, and the other program goes on. (Setup once closed whoever had the file open, and with a program on
    a console all others there: on GitHub's machines their own agent, and the machine was lost.)"""
    said, made, large = tmp / "said", tmp / "large.jxl", tmp / "large.ppm"
    for old in (said, Path(f"{said} begun")):
        old.unlink(missing_ok=True)
    side = 12000
    with open(large, "wb") as f:
        f.write(b"P6\n%d %d\n255\n" % (side, side))
        line = os.urandom(side * 3)
        f.writelines(line[y:] + line[:y] for y in range(side))
    hidden = subprocess.STARTUPINFO(dwFlags=subprocess.STARTF_USESHOWWINDOW, wShowWindow=0)
    other = subprocess.Popen([sys.executable, "-c", SCRIPT, app, large, made, app.with_suffix(".com"), said], creationflags=subprocess.CREATE_NEW_CONSOLE,
                             startupinfo=hidden)
    try:
        until = time.time() + 60
        while not Path(f"{said} begun").is_file() and time.time() < until:
            must(other.poll() is None, f"the other program ended by itself, with {other.returncode}")
            time.sleep(0.05)
        time.sleep(1)
        must(not said.is_file(), "the conversion was over before the install")
        silent(setup)
        must(other.poll() is None, f"an install over this one ended a program that only reads ours, with {other.returncode}")
        must(said.is_file() and said.read_text() != "0", "the conversion wasn't stopped")
        must(not [f for f in tmp.iterdir() if f.name.startswith(made.name)], "the conversion left half a picture")
    finally:
        other.kill()
        other.wait()
        large.unlink()
    print("an install over this one stops its own conversion, and leaves another program alone that reads ours")


def by_hand(setup, command, app, tmp):
    """The setup with its windows over the open viewer: it says that it will close it. "Cancel" leaves the viewer alone and
    one can go back; "OK" closes it. At the end it starts the new one."""
    import ctypes
    from ctypes import wintypes as W
    u32 = ctypes.WinDLL("user32")
    callback = ctypes.WINFUNCTYPE(W.BOOL, W.HWND, W.LPARAM)
    u32.SendMessageTimeoutW.argtypes = [W.HWND, W.UINT, W.WPARAM, ctypes.c_void_p, W.UINT, W.UINT, ctypes.c_void_p]
    u32.PostMessageW.argtypes = [W.HWND, W.UINT, W.WPARAM, W.LPARAM]
    u32.GetParent.restype, u32.GetParent.argtypes = W.HWND, [W.HWND]

    def text(hwnd):
        said = ctypes.create_unicode_buffer(20000)
        u32.SendMessageTimeoutW(hwnd, 0x000D, len(said), said, 2, 1000, None)       # WM_GETTEXT, SMTO_ABORTIFHUNG
        return said.value

    def kind(hwnd):
        name = ctypes.create_unicode_buffer(100)
        u32.GetClassNameW(W.HWND(hwnd), name, 100)
        return name.value

    def visible(parent=None):
        found = []
        look = callback(lambda hwnd, _: bool(u32.IsWindowVisible(W.HWND(hwnd)) and found.append(hwnd)) or True)
        u32.EnumWindows(look, 0) if parent is None else u32.EnumChildWindows(W.HWND(parent), look, 0)
        return found

    def press(button):
        # (What its window is told when it is clicked. A click itself needs the window to be the active one.)
        u32.PostMessageW(u32.GetParent(button), 0x0111, u32.GetDlgCtrlID(W.HWND(button)) & 0xFFFF, button)      # WM_COMMAND, BN_CLICKED
    LOG.unlink(missing_ok=True)
    viewer, _ = shown(command, tmp)
    installer = subprocess.Popen([str(setup), "/CURRENTUSER", "/NORESTART", f"/LOG={LOG}"])
    answers, back, until, seen = ["Cancel", "OK"], False, time.time() + 150, []
    try:
        while installer.poll() is None:
            must(time.time() < until, f"the setup with its windows doesn't come to an end; seen last: {seen[-3:]}")
            time.sleep(0.5)
            for window in visible():
                box = kind(window) == "#32770" and text(window) == "Setup"
                if not (box or kind(window) == "TWizardForm") or not u32.IsWindowEnabled(W.HWND(window)):
                    continue
                parts = {text(h): h for h in visible(window)}
                said = [t for t in parts if t and len(t) < 300]
                if not seen or seen[-1] != said:
                    seen.append(said)
                buttons = {t.replace("&", "").strip("<> "): h for t, h in parts.items() if u32.IsWindowEnabled(W.HWND(h))}
                if box:
                    must(answers and any("is open. Setup will close it now." in t for t in said), f"the setup asks {said}")
                    must(viewer.poll() is None, "the viewer was closed before the setup asked")
                    back = answers[0] == "Cancel"
                    press(buttons[answers.pop(0)])
                elif back:
                    if any("is still open" in t for t in said):
                        must(viewer.poll() is None, "Cancel closed the viewer")
                        must("Back" in buttons, f"after Cancel there is no way back: {said}")
                        press(buttons["Back"])
                        back = False
                elif "I accept the agreement" in buttons and "Next" not in buttons:
                    press(buttons["I accept the agreement"])
                else:
                    for name in ("Next", "Install", "Finish"):
                        if name in buttons:
                            press(buttons[name])
                            break
        must(installer.returncode == 0 and not answers, f"the setup ended with {installer.returncode}, and {answers} weren't asked for; seen: {seen}")
        must(viewer.wait(30) is not None, "")
        # (The new one, by the tick on the last page.)
        must(run("taskkill", "/f", "/im", EXE, capture_output=True).returncode == 0, "the setup didn't start the new viewer")
    finally:
        for p in (viewer, installer):
            if p.poll() is None:
                p.kill()
    installed(app, filetypes.version())
    print("the setup with its windows says that the viewer is open, leaves it at Cancel, and closes it at OK")


def install_for_everybody(setup, app, tmp, registry, before, files_before):
    """Installed for all users, and over itself, where the setup has an administrator's rights: others are left alone then, too."""
    import ctypes
    import winreg
    if not ctypes.WinDLL("shell32").IsUserAnAdmin():
        return print("for everybody: not tried, this is no administrator")
    everybody, menu = Registry(winreg.HKEY_LOCAL_MACHINE), Path(os.environ["ProgramData"]) / r"Microsoft\Windows\Start Menu\Programs"
    keys = (KEY, RECORDS, rf"{WATCHED[3]}\{{6F1C2B9E-4D7A-4E3B-9C8F-2A5D1E7B3C40}}_is1", r"Software\Classes\CLSID\{409607BC-907D-4FB2-89CB-37ADFFFEF8F7}")
    must(not any(everybody.values(k) is not None for k in keys), "it is installed for everybody already")
    silent(setup, "/ALLUSERS", "/TASKS=openwith,thumbnails")
    must(not app.exists(), "installed for everybody, and it lies in one user's own folder")
    app = Path(os.environ["ProgramFiles"]) / NAME / EXE
    installed(app, filetypes.version())
    must(mode(everybody) == "missing" and mode(registry) is None, f"for everybody: {mode(everybody)}, for the user {mode(registry)}")
    leaves_others_alone(setup, app, tmp)            # (Setup knows by itself that it was for everybody.)
    must(all(everybody.values(k) is not None for k in keys) and registry.values(keys[2]) is None, "the second install wasn't for everybody")
    must(list(menu.rglob(f"{NAME}*")), "nothing in everybody's Start menu")
    uninstall(app, registry, before, files_before)
    until = time.time() + 30
    while (left := [k for k in keys if everybody.values(k) is not None] + list(menu.rglob(f"{NAME}*"))) and time.time() < until:
        time.sleep(0.5)
    must(not left, f"left for everybody: {left}")
    print("installed for everybody, over itself, and gone again")


def this_pc():
    """The machine of this PC, as a program's header has it, whatever this Python is made for."""
    import ctypes
    kernel, its, machine = ctypes.WinDLL("kernel32"), ctypes.c_ushort(), ctypes.c_ushort()
    kernel.GetCurrentProcess.restype = ctypes.c_void_p
    kernel.IsWow64Process2.argtypes = [ctypes.c_void_p, ctypes.POINTER(ctypes.c_ushort), ctypes.POINTER(ctypes.c_ushort)]
    must(kernel.IsWow64Process2(kernel.GetCurrentProcess(), ctypes.byref(its), ctypes.byref(machine)), "Windows doesn't say what kind of PC this is")
    return machine.value


def of_this_pc(folder):
    """Both programs, and the licences beside them, are those for this PC."""
    kind = next((k for k, (_, machine, _) in check_package.KINDS.items() if machine == this_pc()), None)
    must(kind, f"there is no program for this PC ({this_pc():#x})")
    for name in check_package.PROGRAMS:
        its = import_check.machine(folder / name)
        must(its == this_pc(), f"{name} is for another processor ({its:#x}) than this PC's ({this_pc():#x})")
    list_of = check_package.unix.notices(check_package.KINDS[kind][2])
    must((folder / "licences.txt").read_bytes().replace(b"\r\n", b"\n") == list_of, f"licences.txt is not the list for {kind}")
    print(f"both programs are the ones for {kind}, as this PC is, and so are the licences")


def why_no_thumbnail(picture, registry):
    """All that tells why there is none, for the log."""
    import platform
    import winreg
    import ask_thumbnail
    print(f"No thumbnail of {picture}; Windows {platform.version()}, Python for {platform.machine()}")
    for who, asked in (("as the Explorer asks", ask_thumbnail.as_explorer), ("asked by this program", ask_thumbnail.answer)):
        try:
            said = asked(picture, full=True)
        except OSError as e:
            said = {"nothing": str(e)}
        print(f"  {who}:", *(f"{k} {v:#x}" if isinstance(v, int) else f"{k} {v}" for k, v in said.items()), sep="\n    ")
    with winreg.OpenKey(winreg.HKEY_LOCAL_MACHINE, r"Software\Microsoft\Windows\CurrentVersion\Policies\System") as k:
        print("  User Account Control (EnableLUA):", winreg.QueryValueEx(k, "EnableLUA")[0])
    print("  an Explorer runs:", "explorer.exe" in run("tasklist", "/fi", "imagename eq explorer.exe", capture_output=True, text=True).stdout.lower())
    for root in (r"Software\Classes", r"Software\Classes\SystemFileAssociations"):
        key = rf"{root}\{picture.suffix}"
        print(f"  {key}:", registry.values(key), *(f"{k} = {registry.values(rf'{key}{chr(92)}ShellEx{chr(92)}{k}')}" for k in registry.keys(rf"{key}\ShellEx")))


def thumbnails(app, registry, tmp):
    """Switched as the setup and the setting do it, in the real registry and with the real Explorer's parts, asked with
    the Explorer's rights (ask_thumbnail.py)."""
    import ask_thumbnail
    ours, own = "{409607BC-907D-4FB2-89CB-37ADFFFEF8F7}", "{e357fccd-a995-4576-b01f-234630154e96}"
    maker = lambda e: (registry.values(rf"Software\Classes\{e}\ShellEx\{own}") or {}).get("")  # noqa: E731
    must(mode(registry) == "missing", "the setup switched no thumbnails on")
    must(maker(".ppm") == ours and maker(".png") is None, f"missing: .ppm is {maker('.ppm')}'s and .png {maker('.png')}'s")
    number = iter(range(100))

    def picture(ext):
        # (A new file each time: of one it knows Windows has the thumbnail already.)
        file = tmp / f"thumbnail {next(number)}{ext}"
        run(app.with_suffix(".com"), "convert", ppm(tmp / "t.ppm"), file, check=True)
        return file

    def made(ext, wanted=None, ask=ask_thumbnail.as_explorer):
        file = picture(ext)
        result = ask(file)["thumbnail"]
        if wanted and result != 0:
            why_no_thumbnail(file, registry)
            must(False, f"{wanted}: {result:#x}")
        return result

    def administrator(when):
        # (What somebody gets whose Explorer runs as administrator, as without User Account Control. Told, not asked for.)
        said = {e: ask_thumbnail.answer(picture(e)) for e in (".ppm", ".png")}
        if any(a["integrity"] > ask_thumbnail.MEDIUM for a in said.values()):
            print(f"{when}, for an Explorer with an administrator's rights:", *(f"{e} {a['thumbnail']:#x}" for e, a in said.items()))
    made(".ppm", "no thumbnail of a PPM")
    there = made(".png")
    administrator("missing")
    run(app.with_suffix(".com"), "thumbnails", "all", check=True)
    made(".png", "all: no thumbnail of a PNG")
    made(".ppm", "all: no thumbnail of a PPM")
    administrator("all")
    bad = tmp / "bad.png"
    bad.write_bytes(b"\x89PNG\r\n\x1a\n" + bytes(1000))
    must(ask_thumbnail.as_explorer(bad)["thumbnail"] != 0, "a thumbnail of a file that is no picture")
    run(app.with_suffix(".com"), "thumbnails", "off", check=True)
    must(maker(".ppm") is None and made(".ppm") != 0 and made(".png") == there, "off: Windows' own aren't what they were")
    for_everybody(app, made, ask_thumbnail, (ours, own))
    run(app.with_suffix(".com"), "thumbnails", "all", check=True)        # (As the uninstaller finds it, which is the hardest for it.)
    made(".ppm", "no thumbnail the second time")
    print("thumbnails: missing, all and off; the Explorer's own way makes them")


def for_everybody(app, made, ask_thumbnail, class_and_maker):
    """Registered for all users, also an Explorer that runs as administrator finds the maker, which passes over the user's own
    classes. Given back, nothing of it stays for everybody."""
    import ctypes
    import winreg
    if not ctypes.WinDLL("shell32").IsUserAnAdmin():
        return print("thumbnails for everybody: not tried, this is no administrator")
    everybody = Registry(winreg.HKEY_LOCAL_MACHINE)
    must(everybody.values(RECORDS) is None, "there are thumbnails for everybody already")

    def its():
        """All keys that `thumbnails` may write to, with what is in them."""
        ours, own = class_and_maker
        keys = [rf"Software\Classes\{e}{part}" for k in filetypes.kinds(app) for e in k["extensions"] for part in ("", r"\ShellEx", rf"\ShellEx\{own}")]
        keys += [rf"Software\Classes\{part}CLSID\{ours}" for part in ("", "Wow6432Node\\")]
        return {key: everybody.values(key) for key in keys}
    before = its()
    run(app.with_suffix(".com"), "thumbnails", "missing", "--all-users", check=True)
    made(".ppm", "for everybody: no thumbnail of a PPM for the Explorer")
    made(".ppm", "for everybody: no thumbnail of a PPM for an administrator's program", ask_thumbnail.answer)
    run(app.with_suffix(".com"), "thumbnails", "off", "--all-users", check=True)
    # (What was chosen stays, for the next setup, until the program is uninstalled; here it would forbid the user's own.)
    must(everybody.values(RECORDS) == {"Mode": "off"} and not everybody.keys(RECORDS), f"off, for everybody: {everybody.values(RECORDS)}")
    winreg.DeleteKey(winreg.HKEY_LOCAL_MACHINE, RECORDS)
    left = [key for key, values in its().items() if values != before[key]]
    must(not left, f"not as it was for everybody: {left[:20]}")
    print("thumbnails for everybody: made for the Explorer and for an administrator's program, and given back")


def mode(registry):
    return (registry.values(RECORDS) or {}).get("Mode")


def updates(setup, app, registry):
    """A silent install over this one leaves the thumbnails as the program has them, whatever was ticked in the last setup."""
    for tasks, last in (("openwith", "off"), ("openwith,thumbnails", "missing")):
        silent(setup, f"/TASKS={tasks}")
        must(mode(registry) == last, f"/TASKS={tasks}: {mode(registry)}")
        for word in ("all", "missing", "off"):
            run(app.with_suffix(".com"), "thumbnails", word, check=True)
            silent(setup)
            must(mode(registry) == word, f"after /TASKS={tasks}, `thumbnails {word}` and a silent update it is {mode(registry)}")
    silent(setup, "/TASKS=openwith,thumbnails")
    print("silent updates leave the thumbnails as they were switched in the program")


def installed(app, version):
    """The program's folder after an install."""
    there = {p.relative_to(app.parent).as_posix() for p in app.parent.rglob("*")}
    thumbs = f"dfv_thumbs-{version}.dll"
    must(there == {*check_package.FILES, thumbs, "unins000.exe", "unins000.dat"}, f"installed: {sorted(there)}")
    size = sum(p.stat().st_size for p in app.parent.rglob("*"))
    # (The limit is for the program's own files, as in check_package.py: the uninstaller is Inno Setup's.)
    own = sum(app.with_name(n).stat().st_size for n in check_package.FILES)
    must(own <= check_package.LIMIT, f"installed its own files take {own:,} bytes")
    must(import_check.machine(app.with_name(thumbs)) == this_pc(), f"{thumbs} is for another processor")
    for name in (*check_package.PROGRAMS, thumbs):
        must(check_package.version_of(app.with_name(name))[1] == version, f"{name} is of another version")
    of_this_pc(app.parent)
    print(f"installed: {len(there)} files, {size:,} bytes ({size / 1048576:.1f} MB)")


def not_ours(new):
    """Of what is new in the registry, what Windows wrote for an app of its Store that it set up meanwhile
    (GitHub's windows-2025 sets up Windows' Security app on 3 of 4 runs, 2026-12-28 and 29). Nothing is, unless
    an app's AppX name is there. Then it is all that DFV would not write: what doesn't name it, in RegisteredApplications
    and in classes that are no file ending's; an ending's class only where it holds an AppX name."""
    text = lambda entry: f"{entry[0]}\\{entry[1] or ''}"
    its = {e for e in new if re.search(r"[\\.]AppX[a-z0-9]{32}(\W|$)", text(e))}
    if not its:
        return set()
    classes, programs = WATCHED[0] + "\\", WATCHED[1]
    of = lambda key: "\\".join(key.split("\\")[:3])
    held = {of(k) for k, _ in its}

    def theirs(entry):
        key = entry[0]
        if re.search("deep.?field|dfv", text(entry), re.I):
            return False
        if key.startswith(classes):
            return of(key) in held or not key.startswith((classes + ".", classes + "SystemFileAssociations"))
        return key == programs or key.startswith(programs + "\\")
    return {e for e in new if theirs(e)}


def uninstall(app, registry, before, files_before):
    silent(app.parent / "unins000.exe")
    until = time.time() + 60
    while True:
        # (Its last part goes on by itself: the folder may be gone before the thumbnails are given back, and then
        # keys go while they are read.)
        try:
            new = registry.everything() - before - SHARED
            stores = not_ours(new)
            if not (app.parent.exists() or new - stores) or time.time() > until:
                break
        except OSError:
            must(time.time() < until, "the registry changes all the time")
        time.sleep(0.5)
    if stores:
        print(f"{len(stores)} new entries of an app of Windows' Store are not looked at")
    left = [f"{k} [{n}]" if n is not None else k for k, n in sorted(new - stores, key=str)]
    must(not left, f"left in the registry: {left[:20]}")
    left = sorted(folders() - files_before)
    must(not left, f"left on the disk: {left[:20]}")
    print("uninstalled: nothing is left")


def main():
    ap = argparse.ArgumentParser(description="Install, update and uninstall the Windows package, on GitHub's machines only.")
    ap.add_argument("what", choices=("install", "update", "portable"))
    ap.add_argument("setup", type=Path, help="the installer, or the zip")
    ap.add_argument("--old", type=Path)
    a = ap.parse_args()
    if os.environ.get("GITHUB_ACTIONS") != "true" or os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted":
        sys.exit("This installs and uninstalls Deep Field Viewer: on GitHub's own machines only.")
    if a.what == "portable":
        # (Windows or GitHub's agent may have the program open for a moment still.)
        with tempfile.TemporaryDirectory(prefix="dfv zip ", ignore_cleanup_errors=True) as folder, zipfile.ZipFile(a.setup) as z:
            z.extractall(folder)
            of_this_pc(Path(folder) / NAME)
            check_package.convert(Path(folder) / NAME / COM, filetypes.version(), Path(folder))
        must(not check_package.faults, "; ".join(check_package.faults))
        print(f"{a.setup.name}: unpacked it converts")
        return
    # (One that hangs says where, before the job's own time is over and its log with it. It takes a minute or two.)
    sys.stdout.reconfigure(line_buffering=True)
    faulthandler.dump_traceback_later(480, exit=True)
    app = Path(os.environ["LOCALAPPDATA"]) / "Programs" / NAME / EXE
    must(not app.parent.exists(), f"{app.parent} is there already")
    registry, version = Registry(), filetypes.version()
    before, files_before = registry.everything(), folders()
    with tempfile.TemporaryDirectory(prefix="dfv setup ") as folder:
        tmp = Path(folder)
        import ask_thumbnail
        ask_thumbnail.lend(tmp)
        old_entry = None
        if a.what == "update":
            silent(a.old, "/CURRENTUSER", "/TASKS=openwith")
            was = a.old.name.split("-")[1]
            must((app.parent / "_internal").is_dir() == (was == "1.1.0") and check_package.version_of(app)[1] == was, f"that was not {was}")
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
            must((registry.values(SETTINGS) or {}).get("a test of the update") == "kept", f"{was}'s settings are gone")
            must(ini.read_text(encoding="utf-8") == "a test of the update", "window.ini is gone")
            ini.unlink()
            must(registry.values(rf"{KEY}\shell\open\command")[""] == old_entry, "the entry is another one")
            lost = old_types - set(registry.values(rf"{KEY}\SupportedTypes"))
            must(not lost, f"no longer offered for {sorted(lost)}")
            # (Who had no thumbnails from us, as there were none then, gets those for what Windows has none for.)
            must(mode(registry) == "missing", f"updated from {was}, and the thumbnails are {mode(registry)}")
            print(f"updated from {was} while it was open: settings and entries kept")
            install_over_open(a.setup, old_entry, app, tmp)
            print("installed over itself while it was open")
        else:
            silent(a.setup, "/CURRENTUSER", "/TASKS=openwith,thumbnails")
        installed(app, version)
        wrong = entries(registry, app, filetypes.kinds(app))
        must(not wrong, f"{len(wrong)} entries, such as {wrong[:5]}")
        print('"Open with" and "Default apps" have every kind that opens')
        convert(app, tmp)
        if a.what == "install":
            thumbnails(app, registry, tmp)
        opens(old_entry or registry.values(rf"{KEY}\shell\open\command")[""], tmp)
        if a.what == "install":
            leaves_others_alone(a.setup, app, tmp)
            updates(a.setup, app, registry)
            run(app.with_suffix(".com"), "thumbnails", "all", check=True)
        uninstall(app, registry, before, files_before)
        if a.what == "install":
            # (The program is gone, as a virus scanner leaves it: the uninstaller gives the thumbnails back itself.)
            silent(a.setup, "/CURRENTUSER", "/TASKS=openwith,thumbnails")
            run(app.with_suffix(".com"), "thumbnails", "all", check=True)
            # (GitHub's agent looks at programs as they start, and has this one open for a moment.)
            until = time.time() + 30
            while app.exists():
                try:
                    app.unlink()
                except PermissionError:
                    must(time.time() < until, f"{app.name} can't be deleted")
                    time.sleep(0.2)
            uninstall(app, registry, before, files_before)
            silent(a.setup, "/CURRENTUSER", "/TASKS=openwith,thumbnails")
            by_hand(a.setup, registry.values(rf"{KEY}\shell\open\command")[""], app, tmp)
            uninstall(app, registry, before, files_before)
            install_for_everybody(a.setup, app, tmp, registry, before, files_before)


if __name__ == "__main__":
    main()
