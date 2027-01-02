"""DIAGNOSIS ONLY (branch install-hang): what goes on in the install test leaves the machine while it runs.

    hang_watch.py start       a process of its own, no child of the step's, that puts what it sees into a check run
    hang_watch.py test ...    test_setup.py with these words, each step and program told to the watcher
"""
import ctypes
import json
import os
import re
import subprocess
import sys
import threading
import time
import urllib.request
from pathlib import Path

HERE = Path(os.environ.get("RUNNER_TEMP", ".")) / "hang"
STEPS = HERE / "steps.txt"


def told(text):
    with open(STEPS, "a", encoding="utf-8") as f:
        f.write(f"{time.strftime('%H:%M:%S', time.gmtime())}.{int(time.time() * 1000) % 1000:03} {text}\n")


# ---------------------------------------------------------------- the test, told

def test():
    sys.path.insert(0, str(Path(__file__).resolve().parent))
    sys.argv = ["test_setup.py", *sys.argv[2:]]
    import ask_thumbnail
    import test_setup
    skip = os.environ.get("DFV_SKIP", "").split()

    @ctypes.WINFUNCTYPE(ctypes.c_int, ctypes.c_uint)
    def pressed(event):
        told(f"!!! console event {event} (0 Ctrl+C, 1 Ctrl+Break, 2 closed) reached the test, process {os.getpid()}")
        return 0
    test.pressed = pressed
    threading.Timer(0, lambda: None).start()
    told(f"=== {' '.join(sys.argv[1:2])}, python {os.getpid()}, parent {os.getppid()}, left out: {skip}")
    ctypes.windll.kernel32.SetConsoleCtrlHandler(pressed, True)

    class Popen(subprocess.Popen):
        def __init__(self, args, *more, **kw):
            line = args if isinstance(args, str) else " ".join(map(str, args))
            if "/VERYSILENT" in line:
                test.n = getattr(test, "n", 0) + 1
                args = [*args, f"/LOG={HERE / f'setup-{os.getpid()}-{test.n}.log'}"]
            self.line = line[-110:]
            super().__init__(args, *more, **kw)
            told(f"  > {self.pid}: {self.line}")

        def wait(self, *a, **kw):
            code = super().wait(*a, **kw)
            told(f"  < {self.pid}: {code}")
            return code
    subprocess.Popen = Popen

    def wrap(module, name):
        its = getattr(module, name)

        def wrapped(*a, **kw):
            told(f"{name}({', '.join(str(x)[-60:] for x in a if isinstance(x, (str, Path)))})")
            if name in skip:
                return None
            back = its(*a, **kw)
            told(f"{name}: done {back if isinstance(back, dict) else ''}")
            return back
        setattr(module, name, wrapped)
    for name in ("silent", "installed", "convert", "opens", "uninstall", "thumbnails", "for_everybody", "updates", "install_over_open", "shown"):
        wrap(test_setup, name)
    for name in ("as_explorer", "answer", "lend"):
        wrap(ask_thumbnail, name)
    try:
        test_setup.main()
    except BaseException as e:
        told(f"!!! the test ends with {e!r}")
        raise
    told("=== the test is done")


# ---------------------------------------------------------------- the one step, by itself

def holders(files):
    """Who has one of these files open, by the Restart Manager: [(pid, name, its type)]. It closes nobody."""
    rm, session, key = ctypes.WinDLL("rstrtmgr"), ctypes.c_ulong(), ctypes.create_unicode_buffer(40)
    if rm.RmStartSession(ctypes.byref(session), 0, key):
        return []
    try:
        names = (ctypes.c_wchar_p * len(files))(*map(str, files))
        rm.RmRegisterResources(session, len(files), names, 0, None, 0, None)
        need, n, why, buf = ctypes.c_uint(), ctypes.c_uint(20), ctypes.c_ulong(), (ctypes.c_ubyte * (668 * 20))()
        if rm.RmGetList(session, ctypes.byref(need), ctypes.byref(n), buf, ctypes.byref(why)):
            return []
        b = bytes(buf)
        return [(int.from_bytes(b[i * 668:i * 668 + 4], "little"), b[i * 668 + 12:i * 668 + 524].decode("utf-16-le").split("\0")[0], b[i * 668 + 652]) for i in range(n.value)]
    finally:
        rm.RmEndSession(session)


def probe(files):
    """Tell who has them open, from when to when, as long as this process lives."""
    there, asked = {}, 0
    while True:
        now = {h for h in holders(files) if h[0] != os.getpid() and "Deep Field Viewer" not in h[1]}
        asked += 1
        for h in now - set(there):
            there[h] = time.time()
            told(f"    probe {asked}: {h} has our program open")
        for h in set(there) - now:
            told(f"    probe {asked}: {h} no longer, after {time.time() - there.pop(h):.2f} s")
        time.sleep(0.02)


def one_step():
    """What a silent install over this program does to others that read its file; then N times: open it, close it, install over it."""
    sys.path.insert(0, str(Path(__file__).resolve().parent))
    import tempfile
    import test_setup as t
    setup, times = sys.argv[2], int(sys.argv[3])
    more = os.environ.get("DFV_SETUP_WORDS", "").split()
    app = Path(os.environ["LOCALAPPDATA"]) / "Programs" / t.NAME / t.EXE

    def install(name, *words):
        log = HERE / f"setup-{name}.log"
        told(f"install {name} {more}")
        r = subprocess.run([setup, "/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART", *words, *more, f"/LOG={log}"], timeout=300)
        said = [x[26:] for x in log.read_text(encoding="utf-8", errors="replace").splitlines() if re.search("using one of|hutting|hut down|open, and is left|Our windows|in use|etrying|rror", x)]
        told(f"install {name}: {r.returncode} {said}")
    install("first", "/CURRENTUSER", "/TASKS=openwith,thumbnails")
    with tempfile.TemporaryDirectory(prefix="dfv setup ") as folder:
        t.silent = lambda setup, *words: install("decoy", *words)
        was = app.stat().st_mtime
        try:
            t.leaves_others_alone(setup, app, Path(folder))
            told("DECOY: after the install it is as it should be")
        except SystemExit as e:
            told(f"DECOY: after the install: {e}")
        # A viewer that a console started, and one by itself.
        pic = t.ppm(Path(folder) / "seen.ppm")
        for how in (["powershell", "-NoProfile", "-Command", f"& '{app}' '{pic}'; Start-Sleep 60"], ["cmd", "/c", "start", "/wait", "", str(app), str(pic)]):
            p = subprocess.Popen(how, creationflags=0x10, startupinfo=subprocess.STARTUPINFO(dwFlags=1, wShowWindow=0))
            time.sleep(6)
            told(f"VIEWER by {how[0]}: {holders([app])}")
            install(f"viewer-{how[0]}")
            told(f"VIEWER by {how[0]}: after: {holders([app])}, {how[0]} {p.poll()}")
            subprocess.run(["taskkill", "/f", "/t", "/pid", str(p.pid)], capture_output=True)
    threading.Thread(target=probe, args=([app, app.with_suffix(".com")],), daemon=True).start()
    with tempfile.TemporaryDirectory(prefix="dfv setup ") as folder:
        command = t.Registry().values(rf"{t.KEY}\shell\open\command")[""]
        for n in range(times):
            t.opens(command, Path(folder))
            for word in ("all", "missing"):
                time.sleep(0.3)
                subprocess.run([app.with_suffix(".com"), "thumbnails", word], stdout=subprocess.DEVNULL)
            install(f"again {n}")
    told("=== the steps are done")


# ---------------------------------------------------------------- the watcher

API = f"https://api.github.com/repos/{os.environ.get('GITHUB_REPOSITORY')}/check-runs"


def api(method, url, body):
    ask = urllib.request.Request(url, json.dumps(body).encode(), method=method, headers={
        "Authorization": f"Bearer {os.environ['GH_TOKEN']}", "Accept": "application/vnd.github+json", "User-Agent": "dfv-hang-watch"})
    with urllib.request.urlopen(ask, timeout=15) as r:
        return json.loads(r.read())


STATES = {0: "init", 1: "ready", 2: "running", 3: "standby", 4: "ended", 5: "waiting", 6: "transition"}


def processes():
    """Every process, from one call to Windows: [pid, parent, name, private MB, working set MB, handles, threads, CPU s, what its threads wait for]."""
    size, need = 1 << 20, ctypes.c_ulong()
    while True:
        buf = ctypes.create_string_buffer(size)
        r = ctypes.windll.ntdll.NtQuerySystemInformation(5, buf, size, ctypes.byref(need)) & 0xFFFFFFFF
        if r != 0xC0000004:
            break
        size *= 2
    u32 = lambda at: int.from_bytes(buf[at:at + 4], "little")     # noqa: E731
    u64 = lambda at: int.from_bytes(buf[at:at + 8], "little")     # noqa: E731
    out, at = [], 0
    while True:
        n, letters, where = u32(at + 4), int.from_bytes(buf[at + 0x38:at + 0x3A], "little"), u64(at + 0x40)
        name = ctypes.string_at(where, letters).decode("utf-16-le") if where else "idle"
        cpu = (u64(at + 0x28) + u64(at + 0x30)) / 1e7
        waits = {}
        for t in range(n):
            th = at + 0x100 + t * 0x50
            state, why = u32(th + 0x44), u32(th + 0x48)
            key = f"wait{why}" if state == 5 else STATES.get(state, str(state))
            waits[key] = waits.get(key, 0) + 1
        out.append((u64(at + 0x50), u64(at + 0x58), name, u64(at + 0xC8) >> 20, u64(at + 0x90) >> 20, u32(at + 0x60), n, round(cpu, 1), waits))
        if not u32(at):
            return out
        at += u32(at)


class Memory(ctypes.Structure):
    _fields_ = [("size", ctypes.c_ulong), ("load", ctypes.c_ulong), *((n, ctypes.c_ulonglong) for n in "total free page_total page_free v_total v_free more".split())]


OURS = ("runner.", "dllhost", "explorer", "python", "deep field", "pwsh", "powershell", "deepfield", "unins", "_unins", "_iu", "conhost", "cmd.exe", "hosted", "provjobd")


def seen(first):
    m = Memory(size=ctypes.sizeof(Memory))
    ctypes.windll.kernel32.GlobalMemoryStatusEx(ctypes.byref(m))
    now = processes()
    lines = [f"memory free {m.free >> 20} of {m.total >> 20} MB, commit free {m.page_free >> 20} of {m.page_total >> 20} MB, {len(now)} processes, "
             f"{sum(p[5] for p in now)} handles, up {ctypes.windll.kernel32.GetTickCount64() // 1000} s"]
    top = {p[0] for k in (3, 7) for p in sorted(now, key=lambda p: -p[k])[:5]}
    for p in now:
        if p[0] in top or p[0] not in first or p[2].lower().startswith(OURS):
            lines.append(f"{'+' if p[0] not in first else ' '}{p[0]:6} <{p[1]:6} {p[2][:34]:34} {p[3]:5} MB {p[4]:5} MB {p[5]:5} h {p[6]:3} t {p[7]:7} s {p[8]}")
    gone = [f"{p} {n}" for p, n in first.items() if p not in {q[0] for q in now}]
    return lines + [f"gone since the start: {gone}"], now


def events():
    out = []
    for log in ("System", "Application"):
        try:
            r = subprocess.run(["wevtutil", "qe", log, "/c:25", "/rd:true", "/f:text", "/q:*[System[TimeCreated[timediff(@SystemTime) <= 900000]]]"], capture_output=True, text=True,
                               errors="replace", timeout=40, creationflags=0x08000000)
            lines = [x.strip() for x in r.stdout.splitlines() if x.strip() and not x.strip().startswith(("Log Name", "Task:", "Level", "Opcode", "Keyword", "User", "Computer"))]
            out += [f"--- {log}", *lines[:200]]
        except Exception as e:
            out.append(f"--- {log}: {e!r}")
    return out


def worker_log():
    """The end of what the runner's own programs log."""
    out = []
    for base in (Path("C:/actions/actions-runner/cached/_diag"), Path(os.environ.get("RUNNER_WORKSPACE", "D:/a/x")).parents[1] / "_diag", *Path("C:/actions").glob("**/_diag"),
                 *Path("C:/actions-runner").glob("**/_diag"), *Path("C:/hostedtoolcache").glob("_diag")):
        for f in base.glob("*.log"):
            if str(f) not in "".join(out):
                out += [f"--- {f}", *f.read_text(encoding="utf-8", errors="replace").splitlines()[-25:]]
    return [x for x in out if not re.search('token|bearer|authoriz|gh[sp]_|eyJ', x, re.I)]


def watch():
    first = {p[0]: p[2] for p in processes()}
    began, sent, last_size, last_move, check, troubled = time.time(), 0, -1, time.time(), None, False
    told_of = set()
    name = f"watch {os.environ['HANG_NAME']}"
    ends = HERE / "end"
    extra, kept, lost = [], [], 0
    while time.time() - began < 1500:
        size = STEPS.stat().st_size if STEPS.exists() else 0
        if size != last_size:
            last_size, last_move = size, time.time()
        still = time.time() - last_move
        over = ends.exists()
        every = 15 if still < 60 else 30
        logs = sorted(HERE.glob("setup-*.log"), key=lambda p: p.stat().st_mtime)[-1:]
        caught = [x for p in logs if p not in told_of for x in p.read_text(encoding="utf-8", errors="replace").splitlines() if "an application using" in x or "hutting" in x]
        if caught and len(caught) > 1:
            told_of.update(logs)
            told(f"!!! {logs[0].name}: {caught}")
            sent = 0
        if time.time() - sent < every and not over:
            time.sleep(0.1)
            continue
        sent = time.time()
        lines, now = seen(first)
        runner = [p for p in now if p[2].lower().startswith("runner.")]
        if (still > 45 or not any("worker" in p[2].lower() for p in runner)) and not troubled and not over:
            troubled = True
            extra = [f"TROUBLE at {time.strftime('%H:%M:%S', time.gmtime())}: nothing new for {still:.0f} s, the runner's programs: {[p[2] for p in runner]}", *events(), *worker_log()]
        steps = STEPS.read_text(encoding="utf-8", errors="replace").splitlines() if STEPS.exists() else []
        setups = sorted(HERE.glob("setup-*.log"), key=lambda p: p.stat().st_mtime)
        setup = []
        for s in setups[-1:]:
            setup = [f"--- {s.name}", *s.read_text(encoding="utf-8", errors="replace").splitlines()[-25:]]
        word = "over" if over else ("TROUBLE" if troubled else "goes on")
        text = "\n".join(["```", *steps[-90:], "", *lines, "", *setup, "", *extra, "```"])
        body = {"output": {"title": f"{word}: {steps[-1][:150] if steps else 'nothing yet'}", "summary": f"{time.strftime('%H:%M:%S', time.gmtime())} UTC, failed sends {lost}", "text": text[:64000]}}
        if over:
            body |= {"status": "completed", "conclusion": "neutral"}
        try:
            if check is None:
                check = api("POST", API, {"name": name, "head_sha": os.environ["GITHUB_SHA"], "status": "in_progress", **body})["id"]
            else:
                api("PATCH", f"{API}/{check}", body)
        except Exception as e:
            lost += 1
            (HERE / "watch-errors.txt").open("a").write(f"{time.time()} {e!r}\n")
        if over:
            return


def start():
    HERE.mkdir(exist_ok=True)
    env = {k: v for k, v in os.environ.items() if k != "RUNNER_TRACKING_ID"}
    # (No console, a group of its own, out of the step's job if that lets it.)
    for flags in (0x01000208, 0x00000208):
        try:
            p = subprocess.Popen([sys.executable, str(Path(__file__).resolve()), "watch"], env=env, creationflags=flags, close_fds=True,
                                 stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=open(HERE / "watch-stderr.txt", "w"))
            print("the watcher is process", p.pid, hex(flags))
            return
        except OSError as e:
            print(e)


if __name__ == "__main__":
    {"start": start, "watch": watch, "test": test, "one": one_step}[sys.argv[1]]()
