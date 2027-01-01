"""The viewer's own window on a Mac (P6-L3b): what window.py runs there. Files from Finder,
the menu bar, full screen, the colours on the screen, second windows, closing, 200 random
lives, leaks, rest, and how long its start takes. (What the parts can do by themselves is
mac_window.py's.)

A menu's entry is chosen and a key pressed inside the program, by AppKit's own means
(`probe_mac.rs`): so nothing depends on what macOS lets a program do to another.
"""
import ctypes
import glob
import json
import os
import plistlib
import random
import re
import select
import shutil
import statistics
import struct
import subprocess
import tempfile
import threading
import time

W = None                      # window.py, as it runs
NAME = "Deep Field Viewer"
APP = ""                      # the program as a bundle, for `open -a`
SHIFT, CONTROL, OPTION, COMMAND = 2, 4, 8, 16
KEYS = {"o": (31, "o"), "s": (1, "s"), "f": (3, "f"), "m": (46, "m"), "h": (4, "h"), "w": (13, "w"), "q": (12, "q"), "v": (9, "v"),
        "1": (18, "1"), "F11": (103, "\uf70e"), "Escape": (53, "\x1b"), "Return": (36, "\r"), "Tab": (48, "\t"), "Space": (49, " "),
        "PageDown": (121, "\uf72d"), "PageUp": (116, "\uf72c")}


def run(*what, seconds=60):
    return subprocess.run(what, capture_output=True, text=True, timeout=seconds, errors="replace")


# ---------------------------------------------------------------- the program

def ends(pid, seconds):
    """Wait until this process has ended; whether it did."""
    try:
        q = select.kqueue()
        got = q.control([select.kevent(pid, select.KQ_FILTER_PROC, select.KQ_EV_ADD | select.KQ_EV_ONESHOT, select.KQ_NOTE_EXIT)], 1, seconds)
        q.close()
        return bool(got)
    except ProcessLookupError:
        return True


def viewer(base):
    class Viewer(base):
        patience = 120                                              # (an Intel Mac takes 25 s for each file panel)

        def mac(self, do="", **more):
            try:
                return self.ask("mac", do=do, **more).get("ok")
            except W.Fault:
                # (What was chosen may have ended it before it could say so.)
                if do in ("choose", "press") and ends(self.pid, 2):
                    return True
                raise

        def words(self):
            """What it said; not what macOS writes in its name (NSLog's lines)."""
            said = super().words().split("\n")
            others = [w for w in said if re.match(r"\d{4}-\d\d-\d\d \d\d:\d\d:\d\d\.\d+ dfv_app\[", w)]
            NSLOG.update(w.split("] ", 1)[-1] for w in others)
            return "\n".join(w for w in said if w not in others)

        def numbers(self):
            """The numbers of its window, of a second one and of a sheet, and whether it is in front."""
            return self.mac()[:4]

        def until(self, what, ready, seconds=15.0):
            try:
                return super().until(what, ready, seconds)
            except W.Fault as e:
                run("screencapture", "-x", os.path.join(W.A.out, f"not-{self.pid}.png"))
                raise W.Fault(f"{e}; {self.mac('how') if self.p.poll() is None else 'it has ended'}") from None

        def panel(self):
            """Wait for the file panel over its window."""
            W.wait("the file panel", lambda: self.numbers()[2] > 0, 100)
            W.must(self.mac("panel"), "a word, and no file panel")

        def choose(self, entry):
            if not self.mac("choose", text=entry):
                raise W.Fault(f"no entry {entry!r} to choose in {self.mac('menus')}")

        def press(self, key, held=0):
            code, text = KEYS[key]
            self.mac("press", text=text, w=code, h=held)

        def full(self):
            """What the viewer thinks, and what the system says."""
            return self.state()["full_screen"], self.pictures()[2]

        def threads(self):
            return len(run("ps", "-M", "-p", str(self.pid)).stdout.strip().split("\n")) - 1

        def cpu(self):
            c = self.ask("cpu")
            return (c["process_user"] + c["process_kernel"]) * 1e3, 0

        def stack(self):
            to = os.path.join(W.A.out, f"sample-{self.pid}.txt")
            run("sample", str(self.pid), "1", "-mayDie", "-file", to)
            try:
                with open(to, errors="replace") as f:
                    text = f.read()
            except OSError:
                return "(no sample)"
            main = text[text.find("Call graph:"):].split("\n    ")
            return " / ".join(line.strip() for line in "\n".join(main[:3]).split("\n") if "dfv_app" in line)[-900:] or main[0][:300]

        def stuck(self):
            W.say("   it says nothing:", self.words() or "(no words)")
            run("screencapture", "-x", os.path.join(W.A.out, f"stuck-{self.pid}.png"))
            return self.stack()

        def fell(self):
            code = self.p.poll()
            if code is None or code >= 0:
                return
            # (macOS writes down where, some seconds later.)
            end = time.time() + 20
            while time.time() < end:
                for path in crashes():
                    with open(path, errors="replace") as f:
                        text = f.read()
                    if f'"pid" : {self.pid},' in text:
                        shutil.copy(path, W.A.out)
                        W.say(f"   signal {-code}:", told(text))
                        return
                time.sleep(1)
            W.say(f"   signal {-code}, and macOS has written nothing down")

        def ended(self, seconds=5.0, since=None, **more):
            since = since or time.time()
            if not ends(self.pid, seconds):
                text = self.stack()
                self.kill()
                raise W.Fault(f"it hangs: {seconds} s after it was closed it runs on; {text}")
            took = (time.time() - since) * 1e3
            super().ended(seconds, since, **more)
            return took
    return Viewer


def crashes():
    folders = [os.path.expanduser("~/Library/Logs/DiagnosticReports"), "/Library/Logs/DiagnosticReports"]
    return [f for folder in folders for f in glob.glob(folder + "/dfv_app*.ips")]


def told(report):
    """The thread that fell, of one of macOS' reports."""
    try:
        d = json.loads(report.split("\n", 1)[1])
        thread = d["threads"][d.get("faultingThread", 0)]
        names = [i.get("name", "?") for i in d["usedImages"]]
        frames = [f"{names[f['imageIndex']]} {f.get('symbol', hex(f['imageOffset']))}" for f in thread["frames"][:30]]
        return json.dumps(d.get("exception")) + " " + json.dumps(d.get("asi")) + "\n        " + "\n        ".join(frames)
    except (KeyError, ValueError, IndexError) as e:
        return f"({e!r}) {report[:3000]}"


class Process:
    """A process somebody else started, with what of Popen is needed."""
    returncode = None

    def __init__(self, pid):
        self.pid, self.args = pid, "open"

    def poll(self):
        try:
            os.kill(self.pid, 0)
        except ProcessLookupError:
            return 0
        return None

    def wait(self, seconds=5):
        if not ends(self.pid, seconds):
            raise subprocess.TimeoutExpired(self.args, seconds)
        return 0

    def kill(self):
        try:
            os.kill(self.pid, 9)
        except ProcessLookupError:
            pass


def running():
    return {int(p) for p in run("pgrep", "-f", os.path.basename(APP) + "/Contents/MacOS/").stdout.split()}


def opened(place, *files, new=True, at_once=(), size=W and W.SIZE, trace=None, **more):
    """The bundle, started as Finder does it. `at_once`: what is opened right after."""
    v = W.Viewer.__new__(W.Viewer)
    env = {**place.env, "DFV_TEST": "1", "DFV_NO_FADE": "1", **more} | ({"DFV_TEST_SIZE": f"{size[0]}x{size[1]}"} if size else {}) | ({"DFV_TRACE": trace} if trace else {})
    before = running()
    said = tempfile.mktemp(dir=W.TMP)
    open(said, "w").close()
    v.started = time.time()
    r = run("open", *(["-n"] if new else []), "-a", APP, *(a for k, x in env.items() if k != "PATH" for a in ("--env", f"{k}={x}")),
            "--stdout", said, "--stderr", said, *files)
    W.must(r.returncode == 0, f"open: {r.stderr}")
    for f in at_once:
        give(f)
    pid = W.wait("the program", lambda: running() - before)
    W.must(len(pid) == 1, f"{len(pid)} programs came")
    v.said, v.asked, v.sock, v.place, v.runtime = open(said, "rb"), None, None, place, env["XDG_RUNTIME_DIR"]
    v.p = Process(pid.pop())
    return v


def give(*files):
    """Files for the program that runs, as by a double click in Finder."""
    r = run("open", "-a", APP, *files)
    W.must(r.returncode == 0, f"open: {r.stderr}")


def bundle():
    global APP
    APP = os.path.realpath(W.TMP) + "/Looked at.app"
    os.makedirs(APP + "/Contents/MacOS")
    shutil.copy(W.A.program, APP + "/Contents/MacOS/dfv_app")
    with open(APP + "/Contents/Info.plist", "wb") as f:
        plistlib.dump({
            "CFBundleIdentifier": "test.dfv.window", "CFBundleName": NAME, "CFBundleExecutable": "dfv_app", "CFBundlePackageType": "APPL",
            "CFBundleShortVersionString": "0", "CFBundleVersion": "0", "LSMinimumSystemVersion": "11.0", "NSHighResolutionCapable": True,
            "CFBundleDocumentTypes": [{"CFBundleTypeName": "Pictures", "CFBundleTypeRole": "Viewer", "LSItemContentTypes": ["public.image"]}],
        }, f)
    r = run("codesign", "-s", "-", "--force", APP)
    W.must(r.returncode == 0, r.stderr)


# ---------------------------------------------------------------- the screen and the hand

class Picture:
    """Pixels, asked one at a time."""

    def __init__(self, w, h, data, stride, at=0, step=4, up=False):
        self.w, self.h, self.data, self.stride, self.at, self.step, self.up = w, h, data, stride, at, step, up

    def rgb(self, x, y):
        i = self.at + (self.h - 1 - y if self.up else y) * self.stride + x * self.step
        b, g, r = self.data[i:i + 3]
        return r, g, b


def bmp(path):
    with open(path, "rb") as f:
        d = f.read()
    at, _, w, h, _, bits, how = struct.unpack_from("<IIiiHHI", d, 10)
    W.must(bits in (24, 32) and how in (0, 3), f"{path}: {bits} bits, {how}")
    return Picture(w, abs(h), d, (w * bits // 8 + 3) // 4 * 4, at, bits // 8, h > 0)


def shot(name, number=None):
    """What the screen has, the whole of it or one window, turned back into sRGB."""
    png = os.path.join(W.A.out, name + ".png")
    r = run("screencapture", "-x", *(["-o", f"-l{number}"] if number else []), png)
    W.must(os.path.exists(png), f"screencapture: {r.stderr}")
    to = tempfile.mktemp(suffix=".bmp", dir=W.TMP)
    r = run("sips", "-m", SRGB, "-s", "format", "bmp", png, "--out", to)
    W.must(os.path.exists(to), f"sips: {r.stdout} {r.stderr}")
    got = bmp(to)
    os.remove(to)
    return got


def dumped(v):
    d = v.ask("dump", overlay=True)
    with open(d["path"], "rb") as f:
        data = f.read()
    os.remove(d["path"])
    return Picture(d["width"], d["height"], data, d["width"] * 4)


def most_off(want, got, dy=0, step=3):
    """How far the screen is from the back buffer at the most, and where. (Not at the
    corners, which macOS rounds.)"""
    most, corner = (-1, None), 36
    for y in range(1, want.h, step):
        for x in range(1 + y % step, want.w, step):
            if min(x, want.w - x) + min(y if not dy else 999, want.h - y) < corner and (min(y, want.h - y) < corner):
                continue
            a, b = want.rgb(x, y), got.rgb(x, y + dy)
            off = max(abs(p - q) for p, q in zip(a, b))
            if off > most[0]:
                most = (off, (x, y, a, b))
    return most


def shows_it(v, name, seconds=6.0, most=None):
    """The screen has the window as it is in the back buffer. How far off it is at the most."""
    # (Which picture it is, is asked here. Into the colours of an Intel Mac's screen and back,
    # dark ends of a channel are rounded by more than MOST: `colours` looks at that.)
    most = (1 if MOST == 1 else 6) if most is None else most
    end = time.time() + seconds
    while True:
        want, got = dumped(v), shot(name, v.numbers()[0])
        same = got.w == want.w and got.h >= want.h
        off = most_off(want, got, got.h - want.h) if same else (999, f"the window is {got.w} x {got.h}, the back buffer {want.w} x {want.h}")
        if off[0] <= most:
            return off[0]
        if time.time() > end:
            raise W.Fault(f"{name}: the screen is another picture than the back buffer: {off}")
        time.sleep(0.2)


class Point(ctypes.Structure):
    _fields_ = [("x", ctypes.c_double), ("y", ctypes.c_double)]


class Hand:
    """The mouse, as if somebody sat there. (Where macOS lets this script: `works`.)"""

    def __init__(self):
        cg = ctypes.CDLL("/System/Library/Frameworks/ApplicationServices.framework/ApplicationServices")
        cg.CGEventCreateMouseEvent.restype = cg.CGEventCreateScrollWheelEvent.restype = ctypes.c_void_p
        cg.CGEventCreateMouseEvent.argtypes = [ctypes.c_void_p, ctypes.c_uint32, Point, ctypes.c_uint32]
        cg.CGEventCreateScrollWheelEvent.argtypes = [ctypes.c_void_p, ctypes.c_uint32, ctypes.c_uint32, ctypes.c_int32]
        cg.CGEventCreateKeyboardEvent.restype = ctypes.c_void_p
        cg.CGEventCreateKeyboardEvent.argtypes = [ctypes.c_void_p, ctypes.c_uint16, ctypes.c_bool]
        cg.CGEventSetFlags.argtypes = [ctypes.c_void_p, ctypes.c_uint64]
        cg.CGEventPost.argtypes = [ctypes.c_uint32, ctypes.c_void_p]
        cg.CGEventSetIntegerValueField.argtypes = [ctypes.c_void_p, ctypes.c_uint32, ctypes.c_int64]
        cg.CFRelease.argtypes = [ctypes.c_void_p]
        cg.CGPreflightPostEventAccess.restype = ctypes.c_bool
        self.cg, self.at = cg, Point(0, 0)
        self.works = cg.CGPreflightPostEventAccess()

    def post(self, e):
        self.cg.CGEventPost(0, e)
        self.cg.CFRelease(e)

    def mouse(self, kind, x, y, button=0, times=1):
        self.at = Point(x, y)
        e = self.cg.CGEventCreateMouseEvent(None, kind, self.at, button)
        self.cg.CGEventSetIntegerValueField(e, 1, times)            # (kCGMouseEventClickState)
        self.post(e)
        time.sleep(0.02)

    def key(self, name, held=0):
        """`held`: as for Viewer.press."""
        for down in (True, False):
            e = self.cg.CGEventCreateKeyboardEvent(None, KEYS[name][0], down)
            self.cg.CGEventSetFlags(e, held << 16)
            self.post(e)
            time.sleep(0.03)

    def move(self, x, y):
        self.mouse(5, x, y)

    def click(self, x, y, times=1):
        self.move(x, y)
        for n in range(1, times + 1):
            self.mouse(1, x, y, times=n)
            self.mouse(2, x, y, times=n)

    def drag(self, start, end, steps=12):
        self.move(*start)
        self.mouse(1, *start)
        for i in range(1, steps + 1):
            self.mouse(6, *(a + (b - a) * i / steps for a, b in zip(start, end)))
        self.mouse(2, *end)

    def wheel(self, turns):
        for _ in range(abs(turns)):
            self.post(self.cg.CGEventCreateScrollWheelEvent(None, 1, 1, 1 if turns > 0 else -1))
            time.sleep(0.01)


def mac(base):
    class Mac(base):
        wayland = None                                              # (neither that nor X11)

        def __init__(self):
            super().__init__()
            self.hand = Hand()
            self.by_menu = 0

        def move(self, x, y):
            self.hand.move(x, y)

        def wheel(self, turns):
            self.hand.wheel(turns)

        def press_close(self, v):
            # (Its entry is grey as long as the window hasn't the keyboard.)
            if v.mac("choose", text="Close"):
                self.by_menu += 1
            else:
                v.ask("close")
    return Mac


# ---------------------------------------------------------------- what is to hold

SRGB = "/System/Library/ColorSync/Profiles/sRGB Profile.icc"
NSLOG = set()                 # what macOS has said in the program's name
PANELS = True                 # the system gives file panels
FULL = True                   # the system takes a window into full screen
DOCK = True                   # the system gets one into the Dock, and says so
ABOUT = True                  # the system's window about a program comes
MOST = 1                      # how far a colour on the screen may be off (3 with an Intel Mac's own profile)


def settled(v, full, what, seconds=12.0):
    """The viewer and the system are both in full screen, or both out of it, and stay so."""
    end = time.time() + seconds
    since = None
    while time.time() < end:
        is_, size = v.full(), tuple(v.state()["client"])
        if is_ == (full, full) and size != (0, 0) and (size != W.SIZE) == full:
            since = since or time.time()
            if time.time() - since > 1.0:
                return
        else:
            since = None
        time.sleep(0.03)
    raise W.Fault(f"{what}: (the viewer, the system) are {is_}, {size}, and should be {full}; {v.mac('how')}; now {time.time():.3f}")


# What this Mac does for a program with nothing of ours in it.
BARE = """
import AppKit
let began = Date()
func say(_ what: String) { print(String(format: "%@ %.0f", what, Date().timeIntervalSince(began) * 1000)); fflush(stdout) }
final class Bare: NSObject, NSApplicationDelegate, NSWindowDelegate {
    var window: NSWindow!
    var turns = 0
    func after(_ s: Double, _ f: @escaping () -> Void) { DispatchQueue.main.asyncAfter(deadline: .now() + s, execute: f) }
    func applicationDidFinishLaunching(_ n: Notification) {
        window = NSWindow(contentRect: NSRect(x: 100, y: 100, width: 900, height: 600), styleMask: [.titled, .closable, .miniaturizable, .resizable], backing: .buffered, defer: false)
        window.collectionBehavior = [.fullScreenPrimary]
        window.delegate = self
        window.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)
        after(1) { say("dock?"); self.window.miniaturize(nil) }
        after(4) { say("undock?"); self.window.deminiaturize(nil) }
        after(7) { say("full?"); self.window.toggleFullScreen(nil) }
        after(40) { self.panel() }
    }
    func panel() {
        say("panel?")
        let p = NSOpenPanel()
        p.beginSheetModal(for: window) { _ in }
        say(window.attachedSheet is NSSavePanel ? "panel" : "no panel")
        say("about?")
        NSApp.orderFrontStandardAboutPanel(nil)
        after(1) { say("about"); exit(0) }
    }
    func windowDidMiniaturize(_ n: Notification) { say("dock") }
    func windowDidDeminiaturize(_ n: Notification) { say("undock") }
    func windowDidChangeOcclusionState(_ n: Notification) { say(window.occlusionState.contains(.visible) ? "seen" : "unseen") }
    func windowWillEnterFullScreen(_ n: Notification) { say("goes-in") }
    func windowDidFailToEnterFullScreen(_ w: NSWindow) { say("failed-in") }
    func windowDidEnterFullScreen(_ n: Notification) {
        say("in")
        if turns < 3 { turns += 1; DispatchQueue.main.async { say("out?"); self.window.toggleFullScreen(nil) } }
    }
    func windowWillExitFullScreen(_ n: Notification) { say("goes-out") }
    func windowDidExitFullScreen(_ n: Notification) {
        say("out")
        if turns < 3 { DispatchQueue.main.async { say("full?"); self.window.toggleFullScreen(nil) } }
    }
}
let bare = Bare()
NSApplication.shared.setActivationPolicy(.regular)
NSApplication.shared.delegate = bare
NSApplication.shared.run()
"""


def bare(place, name):
    """The same asked of the system by a program of thirty lines: what it doesn't get, the viewer can't."""
    global FULL, DOCK, ABOUT
    source = W.TMP + "/bare.swift"
    with open(source, "w") as f:
        f.write(BARE)
    r = run("swiftc", "-O", "-o", W.TMP + "/bare", source, seconds=300)
    W.must(r.returncode == 0, f"swiftc: {r.stderr[-1500:]}")
    try:
        said = run(W.TMP + "/bare", seconds=240).stdout
    except subprocess.TimeoutExpired as e:
        said = (e.stdout or b"").decode() + "\nNOTHING MORE in 240 s"
    W.note(f"{name}: a bare program of AppKit's (ms): {', '.join(said.split(chr(10)))}")
    # What nobody holds in it.
    p = subprocess.Popen([W.TMP + "/bare"], stdout=subprocess.DEVNULL)
    time.sleep(3)
    known, unknown, _ = leaked(run("leaks", str(p.pid), seconds=300).stdout)
    W.note(f"{name}: leaks in it: {known} connections to com.apple.linkd, {len(unknown)} others: "
           + "; ".join(f"{u} {of_what(p.pid, int(re.search(r'0x[0-9a-f]+', u)[0], 16))}" for u in unknown[:3]))
    p.kill()
    p.wait()
    FULL, DOCK, ABOUT = (re.search(rf"^{word} ", said, re.M) is not None for word in ("in", "dock", "about"))
    # (An Intel Mac of GitHub's came with it after 48 s once, 2026-12-25, and not at all at
    # other times: AppKit answers nothing meanwhile, and nothing else can be looked at.)
    about = [float(t) for t in re.findall(r"^about\?? ([0-9.]+)", said, re.M)]
    ABOUT = ABOUT and about[-1] - about[0] < 10_000


def into_the_dock(v, name, by):
    by()
    W.wait("it in the Dock", lambda: v.mac("how")["minimised"])
    try:
        v.until("it to be put away", lambda s: s["client"] == [0, 0], 5)
    except W.Fault as e:
        W.must(not DOCK, str(e))
        W.note(f"{name}: in the Dock by AppKit's word, but the viewer wasn't told: nor is a bare program on this Mac")


def out_of_the_dock(v, name):
    W.wait("it out of the Dock", lambda: not v.mac("how")["minimised"])
    v.until("its window again", lambda s: tuple(s["client"]) == W.SIZE)


def gives_panels(place, name):
    """A file panel is a program of the system's own. An Intel runner's doesn't always answer:
    AppKit waits for minutes then, and may have none. What needs one is left out there."""
    global PANELS
    with opened(place, W.picture("1.jpg"), size=W.SIZE) as v:
        v.patience = 150
        v.shows("1.jpg", 60)
        # What the window's thread does while it waits.
        look = threading.Timer(12, lambda: run("sample", str(v.pid), "2", "-file", os.path.join(W.A.out, name + ".txt")))
        look.start()
        since = time.time()
        v.choose("Open\u2026")
        try:
            W.wait("a panel, or a word that there is none", lambda: v.numbers()[2] > 0, 140, 0.2)
            PANELS = v.mac("panel")
        except TimeoutError:
            PANELS = False
            return W.note(f"{name}: NO FILE PANEL: AppKit hasn't come back with one after {time.time() - since:.0f} s")
        finally:
            look.cancel()
        took = time.time() - since
        time.sleep(2)
        # (It was 49 s once on the Intel runner, and then the next took more than two minutes.)
        slow, PANELS = PANELS and took > 20, PANELS and took <= 20
        W.note(f"{name}: {'A FILE PANEL TOO LATE TO TEST WITH' if slow else 'a file panel' if PANELS else 'NO FILE PANEL: this Mac gives none, and the viewer says so'} after {took:.1f} s")
        run("screencapture", "-x", os.path.join(W.A.out, name + ".png"))
        if PANELS or slow:
            v.mac("refuse")
            W.wait("it to go", lambda: v.numbers()[2] == 0, 60)
            v.close()


def finder(place, name):
    p = W.picture
    trace = tempfile.mktemp(dir=W.TMP)
    # Started with a file: it is there when the window is, as from the command line.
    with opened(place, p("1.jpg"), size=W.SIZE, trace=trace) as v:
        s = v.shows("1.jpg", 40)
        W.must(s["text"]["empty_text"] is None if "text" in s else True, "an empty window came first")
        W.say("    ", {k: s.get(k) for k in ("client", "dpi", "first_by", "first_miss")}, v.mac("menus"))
        off = shows_it(v, name + "-1-started")
        for i, file in enumerate(["2.jpg", "3.jpg", "4.jpg", "1.jpg"]):
            since = time.time()
            give(p(file))
            v.shows(file)
            if i == 1:
                into_the_dock(v, name, lambda: v.choose("Minimize"))
        W.must(len(running()) == 1, "a second program came")
        out_of_the_dock(v, name)
        give(p("2.jpg"), p("3.jpg"))
        v.shows("2.jpg")
        # While a dialog of ours is over it a file waits.
        v.ask("second", do="dialog", w=300, h=200)
        give(p("4.jpg"))
        time.sleep(1)
        W.must(v.state()["store"]["path"].endswith("/2.jpg"), "a file was opened under a dialog")
        v.ask("second", do="close")
        v.shows("4.jpg")
        # While the system's is: the file is the answer, and that goes.
        if PANELS:
            v.choose("Open\u2026")
            v.panel()
            run("screencapture", "-x", os.path.join(W.A.out, name + "-2-dialog.png"))
        give(p("1.jpg"))
        v.shows("1.jpg")
        W.must(v.numbers()[2] == 0, "the file dialog stays")
        shows_it(v, name + "-3-at-last")
        v.choose(f"Quit {NAME}")
        W.note(f"{name}: by the menu's Quit it is gone in {v.ended():.0f} ms; the screen is {off} off the back buffer at the most")
    steps, pictures = W.steps_of(trace)
    W.must(steps, "no steps: it didn't end in order")
    W.must(pictures and pictures[0]["trigger"] == "argv" and pictures[0]["file"].endswith("1.jpg"), f"the first picture came as {pictures[:1]}")
    W.note(f"{name}: started by `open` with a file: " + ", ".join(f"{k} {(t - v.started) * 1e3:.0f}" for k, t in sorted(steps.items(), key=lambda s: s[1]) if t) + " ms")

    # Without a file, and one is given at any time while it starts.
    with opened(place, size=W.SIZE) as v:
        v.until("its words", lambda s: s["text_ready"], 40)
        W.must(v.state()["store"] is None, "a picture came")
        give(p("3.jpg"))
        v.shows("3.jpg")
        since = time.time()
        v.choose(f"Quit {NAME}")
        v.ended(since=since)
    late = 0
    for i in range(8):
        file = ["1.jpg", "2.jpg", "3.jpg", "4.jpg"][i % 4]
        with opened(place, *([p("away/drop.jpg")] if i % 2 else []), size=W.SIZE, at_once=[p(file)]) as v:
            v.shows(file, 40)
            late += 1
            v.close()
    W.note(f"{name}: {late} of 8 files given while it started were shown")


def names(place, name):
    """A name that macOS has in one way of writing and gets in another."""
    folder = W.TMP + "/names"
    os.makedirs(folder)
    ways = {"b\u00e9.jpg": "be\u0301.jpg", "c\u304b\u3099.jpg": "c\u304c.jpg", "d\ud55c.jpg": "d\u1112\u1161\u11ab.jpg"}
    shutil.copy(W.picture("4.jpg"), folder + "/a.jpg")
    for has in ways:
        shutil.copy(W.picture("1.jpg"), folder + "/" + has)
    shutil.copy(W.picture("2.jpg"), folder + "/e.jpg")
    order = ["a.jpg", *ways, "e.jpg"]
    W.must(sorted(os.listdir(folder)) == sorted(order), f"the disk writes them otherwise: {os.listdir(folder)}")
    with opened(place, folder + "/a.jpg", size=W.SIZE) as v:
        v.shows("a.jpg", 40)
        for i, (has, also) in enumerate(ways.items(), 1):
            for by in (has, also):
                for key, to in (("PageDown", order[i + 1]), ("PageUp", order[i - 1])):
                    give(f"{folder}/{by}")
                    v.until(f"{by!a}", lambda s: s["store"] and s["store"]["path"].split("/")[-1] in (has, also) and s["complete"] and s["pending_path"] is None)
                    v.press(key)
                    v.shows(to)
        v.close()
    W.note(f"{name}: {len(ways)} names in two ways of writing each are paged from, on and back")


def menus(place, name):
    p, did = W.picture, []

    def do(entry, what, ready):
        v.choose(entry)
        v.until(f"{entry}: {what}", ready)
        did.append(entry)

    def asks(entry, by):
        by()
        v.panel()
        time.sleep(0.6)
        run("screencapture", "-x", os.path.join(W.A.out, f"{name}-{entry[:4].strip()}.png"))
        v.mac("refuse")
        W.wait(f"{entry}: it to go", lambda: v.numbers()[2] == 0)
    with opened(place, p("1.jpg"), size=W.SIZE) as v:
        v.shows("1.jpg", 40)
        W.wait("it to be in front", lambda: v.numbers()[3])
        all_ = v.mac("menus")
        W.say("    ", *all_)
        for entry in ("Open\u2026", "Save as\u2026") if PANELS else ():
            asks(entry, lambda: v.choose(entry))
            asks(entry, lambda: v.press("o" if entry[0] == "O" else "s", COMMAND))
            did.append(entry)
        do("Zoom", "larger", lambda s: s["client"][0] > W.SIZE[0] + 50)
        shows_it(v, name + "-zoomed")
        do("Zoom", "as before", lambda s: W.near(s["client"], W.SIZE))
        if FULL:
            v.choose("Enter Full Screen")
            settled(v, True, "the menu's Enter Full Screen")
            shows_it(v, name + "-full")
            W.must(any("Exit Full Screen" in m for m in v.mac("menus")), f"no way out in {v.mac('menus')}")
            v.choose("Exit Full Screen")
            settled(v, False, "the menu's Exit Full Screen")
            did.append("Enter/Exit Full Screen")
        into_the_dock(v, name, lambda: v.choose("Minimize"))
        give()
        out_of_the_dock(v, name)
        did.append("Minimize")
        do(f"Hide {NAME}", "away", lambda s: s["client"] == [0, 0])
        give()
        v.until("it shown again", lambda s: tuple(s["client"]) == W.SIZE)
        for entry in ("Hide Others", "Show All"):
            v.choose(entry)
            time.sleep(0.3)
            did.append(entry)
        W.must(tuple(v.state()["client"]) == W.SIZE, "it has gone itself")
        if ABOUT:
            v.choose(f"About {NAME}")
            time.sleep(1)
            run("screencapture", "-x", os.path.join(W.A.out, name + "-about.png"))
            v.choose("Close")                                       # (that window, which is in front)
            time.sleep(0.5)
            W.must(v.p.poll() is None, "it was closed with its About window")
            did.append(f"About {NAME}")
        else:
            W.note(f"{name}: About LEFT OUT: a bare program's doesn't come on this Mac either")
        shows_it(v, name + "-after-all")
        # By their keys.
        into_the_dock(v, name, lambda: v.press("m", COMMAND))
        give()
        out_of_the_dock(v, name)
        W.wait("the keyboard", lambda: v.state()["foreground"] and v.numbers()[3])
        v.press("PageDown")
        v.shows("2.jpg")
        v.press("1")
        v.until("the key 1", lambda s: s["zoom"] == 1)
        v.press("f")
        v.until("the key F", lambda s: s["fitted"])
        v.press("w", COMMAND)
        v.ended()
        did.append("Close")
    for how in ("choose", "press"):
        with opened(place, p("1.jpg"), size=W.SIZE) as v:
            v.shows("1.jpg", 40)
            W.wait("it to be in front", lambda: v.numbers()[3])
            v.choose(f"Quit {NAME}") if how == "choose" else v.press("q", COMMAND)
            v.ended()
    did.append(f"Quit {NAME}")
    W.note(f"{name}: did their work: {', '.join(did)}; there are {len(all_)} entries: {', '.join(all_)}")


def full_screen(place, name):
    if not FULL:
        return W.note(f"{name}: LEFT OUT: this Mac takes no program's window into full screen")
    with opened(place, W.picture("1.jpg"), size=W.SIZE) as v:
        v.shows("1.jpg", 40)
        W.wait("it to be in front", lambda: v.numbers()[3])
        time.sleep(1)

        def timed(way, by, full):
            since = time.time()
            by()
            seen = {}
            end = since + 6
            while time.time() < end and len(seen) < 3:
                s, there = v.state(), v.pictures()[2]
                now = (time.time() - since) * 1e3
                if s["full_screen"] == full:
                    seen.setdefault("viewer", now)
                if there == full:
                    seen.setdefault("system", now)
                if (tuple(s["client"]) != W.SIZE) == full:
                    seen.setdefault("size", now)
            settled(v, full, way)
            W.note(f"{name}: {way}: " + ", ".join(f"{k} after {t:.0f}" for k, t in seen.items()) + " ms")
        for way, by in [("F11", lambda: v.press("F11")), ("Control+Command+F", lambda: v.press("f", COMMAND | CONTROL)),
                        ("the menu", lambda: v.choose("Exit Full Screen" if v.full()[1] else "Enter Full Screen"))]:
            timed(way + ", in", by, True)
            s = v.state()
            W.must(not s["bar"]["visible"] and not s["bar"]["built"] and not s["watching"], f"there is a bar: {s['bar']}")
            W.must(not s["toolbar_visible"], "the toolbar is there")
            shows_it(v, f"{name}-{way.split('+')[0].split()[-1]}")
            v.press("PageDown")
            time.sleep(0.5)
            timed(way + ", out", by, False)
            s = v.state()
            W.must(s["toolbar_visible"] and s["status_visible"], "the strips are missing")
            shows_it(v, name + "-out")
        v.press("F11")
        settled(v, True, "F11")
        v.press("Escape")
        settled(v, False, "Esc")
        # One key after the other, faster than the system: the last word that came counts.
        # (While a window is on its way AppKit doesn't pass every key on.)
        r, came = random.Random(W.A.seed), []

        def told(what):
            return [t[0] for t in v.mac("how")["told"] if t[0].startswith(what)]
        for n in (2, 3, 4, 5, 2, 3):
            began, keys, wants = v.full()[0], len(told("key")), len(told("wants"))
            for _ in range(n):
                v.press("F11")
                time.sleep(r.choice([0, 0, 0.05, 0.3, 0.8]))
            time.sleep(1)
            keys, wants = len(told("key")) - keys, len(told("wants")) - wants
            W.must(keys == wants >= 1, f"F11 {n} times: {keys} keys came, and {wants} times it changed its mind; {v.mac('how')}")
            settled(v, began ^ bool(keys % 2), f"F11 {n} times, of which {keys} came", 20)
            came.append(f"{keys} of {n}")
        W.note(f"{name}: F11 pressed in haste: {', '.join(came)} came through AppKit, and the last of them held")
        if v.full()[0]:
            v.press("F11")
            settled(v, False, "F11")
        shows_it(v, name + "-after-many")
        # A new file, and the end, in full screen.
        v.press("F11")
        settled(v, True, "F11")
        give(W.picture("3.jpg"))
        v.shows("3.jpg")
        settled(v, True, "a file from Finder")
        v.press("w", COMMAND)
        W.note(f"{name}: closed in full screen: gone in {v.ended(8):.0f} ms")


def chart_file():
    """Tiles of 40 px: (path, width, height, the colour of the tile at (x, y)). The first ten rows
    are the 160 colours of mac_window.rs, the last two the ends of each channel and greys."""
    path = W.PICTURES + "/chart/chart.ppm"
    os.makedirs(os.path.dirname(path), exist_ok=True)

    def colour(x, y):
        if y < 10:
            return x * 16, y * 27, (x * 5 + y * 3) % 9 * 31
        i = y * 16 + x - 160
        return tuple(255 * (i >> k & 1) for k in range(3)) if i < 8 else (i * 8, i * 8, i * 8) if i < 24 else (i * 8, 255 - i * 8, 128)
    with open(path, "wb") as f:
        f.write(b"P6 640 480 255\n")
        for y in range(480):
            f.write(b"".join(bytes(colour(x, y // 40)) * 40 for x in range(16)))
    return path, 16, 12, colour


def sips(*what):
    r = run("sips", *what)
    W.must(r.returncode == 0, f"sips {what}: {r.stdout} {r.stderr}")


def as_the_screen(want, png):
    """(What this capture has, what it should have) in the screen's own colours: `want` turned
    into them by the system, once, where turning the capture back into sRGB rounds twice."""
    to = tempfile.mktemp(dir=W.TMP)
    stride = want.w * 4
    rows = b"".join(want.data[y * stride:(y + 1) * stride] for y in range(want.h))
    with open(to + "-1.bmp", "wb") as f:
        f.write(b"BM" + struct.pack("<IIIIiiHHIIiiII", 54 + len(rows), 0, 54, 40, want.w, -want.h, 1, 32, 0, len(rows), 2835, 2835, 0, 0) + rows)
    sips("--extractProfile", to + ".icc", png)
    sips("-s", "format", "tiff", "--embedProfile", SRGB, to + "-1.bmp", "--out", to + "-2.tif")
    sips("-s", "format", "bmp", "--matchTo", to + ".icc", to + "-2.tif", "--out", to + "-3.bmp")
    sips("-s", "format", "bmp", png, "--out", to + "-4.bmp")
    return bmp(to + "-4.bmp"), bmp(to + "-3.bmp")


def colours(place, name):
    path, across, down, colour = chart_file()
    with W.Viewer(place, path) as v:
        v.shows("chart.ppm", 40)
        v.key("1")
        for how in ("window", "full") if FULL else ("window",):
            if how == "full":
                v.press("F11") if v.numbers()[3] else v.key("F11")
                settled(v, True, "F11")
                v.key("1")
            s = v.until("100%", lambda s: s["zoom"] == 1)
            shows_it(v, f"{name}-{how}")
            time.sleep(0.5)
            want, got = dumped(v), shot(f"{name}-{how}", v.numbers()[0])
            own, should = as_the_screen(want, os.path.join(W.A.out, f"{name}-{how}.png"))
            canvas = [s["canvas"][k] for k in "xywh"]
            x0, y0 = canvas[0] + canvas[2] / 2 - s["cx"], canvas[1] + canvas[3] / 2 - s["cy"]
            off, ends, buffer, screen = [], [], [], []

            def apart(a, b):
                return max(abs(p - q) for p, q in zip(a, b))
            for y in range(down):
                for x in range(across):
                    at = int(x0 + x * 40 + 20), int(y0 + y * 40 + 20)
                    if not (canvas[0] <= at[0] < canvas[0] + canvas[2] and canvas[1] <= at[1] < canvas[1] + canvas[3]):
                        continue
                    was, there = colour(x, y), (at[0], at[1] + got.h - want.h)
                    (off if y < 10 else ends).append((apart(got.rgb(*there), was), was, got.rgb(*there)))
                    buffer.append(apart(want.rgb(*at), was))
                    screen.append((apart(own.rgb(*there), should.rgb(*at)), was, own.rgb(*there), should.rgb(*at)))
            for v_ in (off, ends, screen):
                v_.sort()
            W.note(f"{name}: {how}: in the back buffer {max(buffer)} off; the capture turned back into sRGB: of {len(off)} colours the middle one "
                   f"{off[len(off) // 2][0]}, the worst {off[-1]}; of {len(ends)} ends and greys the worst {ends[-1]}; in the screen's own colours, "
                   f"of all {len(screen)} the middle one {screen[len(screen) // 2][0]}, the worst {screen[-1]}")
            W.must(len(off) == 160 and max(buffer) == 0 and off[-1][0] <= MOST and screen[-1][0] <= MOST, f"the colours are off: {off[-5:]}, {screen[-5:]}")
        # And the whole screen, as anybody's picture of it has it.
        shot(name + "-screen")
        if FULL:
            v.key("F11")
            settled(v, False, "F11")
        v.close()


def seconds(place, name):
    with W.Viewer(place, W.picture("1.jpg")) as v:
        v.shows("1.jpg")
        W.wait("it to be in front", lambda: v.numbers()[3])
        for kind in ("open", "dialog"):
            W.must("ok" in v.ask("second", do=kind, w=500, h=320), "no second window")
            number = W.wait("its window", lambda: v.numbers()[1])
            time.sleep(1)
            heard = v.ask("second")["ok"]
            W.must(heard["client"] == [500, 320] and heard["front"], f"{heard}")
            got = shot(f"{name}-{kind}", number)
            # (A window over another belongs to it: on macOS 26 both are in the picture.)
            left, top = 0, got.h - 320
            if got.w != 500:
                # (winit has its place from the corner of the other's client area.)
                first, its = v.mac("place"), v.mac("second's place")
                left, top = its[0], first[4] + its[1] + its[4]
            worst = (-1, None)
            for y in range(3, 320 - 30, 7):
                for x in range(3, 500, 7):
                    is_, was = got.rgb(left + x, top + y), (x & 255, y & 255, (x ^ y) & 255)
                    worst = max(worst, (max(abs(a - b) for a, b in zip(is_, was)), (x, y, is_, was)))
            W.must(worst[0] <= (1 if MOST == 1 else 6), f"{kind}: the second window's colours are off: {worst}")
            v.press("Return")
            W.wait("its key", lambda: any("Enter" in e for e in v.ask("second")["ok"]["heard"]))
            if kind == "dialog":
                v.press("PageDown")
                v.press("o", COMMAND)
                v.press("q", COMMAND)
                time.sleep(1)
                W.must(v.p.poll() is None and v.numbers()[2] == 0 and v.state()["store"]["path"].endswith("/1.jpg"), "something was done behind a dialog")
            v.press("w", COMMAND) if kind == "open" else v.ask("second", do="close")
            W.wait("it to go", lambda: not v.ask("second")["ok"]["open"])
            shows_it(v, f"{name}-{kind}-after")
        # With one open the program ends all the same.
        v.ask("second", do="open", w=500, h=320)
        v.choose(f"Quit {NAME}")
        v.ended()
    W.note(f"{name}: a second window and a dialog show their colours, hear their keys and go")


CLOSING = ["chosen", "asked to close", "closed", "the loop is over", "put away"]


def closed_in_a_load(place, name):
    """Closed while a picture loads, each time, and with one that is there; and what a close
    waits for: the menu's entry chosen, the window asked, gone, the loop left, all put away
    (`probe_mac::last_words`), the process gone."""
    r, slow, rounds = random.Random(W.A.seed), [], ["a load", "nothing"]
    for what in rounds:
        took, steps, tries = [], [], 0
        longest = 0.1                                               # s it is left to load at the most
        place.by_menu = 0
        while len(took) < 24:
            tries += 1
            W.must(tries <= 90, f"only {len(took)} of {tries - 1} were loading")
            said = tempfile.mktemp(dir=W.TMP)
            with W.Viewer(place, W.picture("big/big.png" if what == "a load" else "1.jpg"), DFV_TEST_CLOSING=said) as v:
                if what == "a load":
                    # (Or its end, when that came before the first look: another try then.)
                    v.until("the load", lambda s: s["window_shown"] and (s["loading"] or s["complete"]), 40)
                    time.sleep(r.random() * longest)
                    loading = v.state()["loading"]
                    # (Where a load takes hardly longer than that, it is closed sooner.)
                    longest = min(0.1, longest * 1.1) if loading else longest * 0.8
                else:
                    v.shows("1.jpg", 40)
                    loading = True
                since = time.time()
                place.press_close(v)
                took_ = v.ended(5, since)
            if not loading:                                         # (it was quicker than this script)
                continue
            took.append(took_)
            with open(said) as f:
                last = {k: t for k, t in json.load(f)}              # (the last of each)
            at = [since] + [last.get(k) for k in CLOSING] + [since + took_ / 1e3]
            steps.append([(b - a) * 1e3 if a and b else None for a, b in zip(at, at[1:])])
        names = [*CLOSING, "the process gone"]

        def told(row):
            return ", ".join(f"{k} {t:.0f}" for k, t in zip(names, row) if t is not None)
        middle = [statistics.median(c) if (c := [row[i] for row in steps if row[i] is not None]) else None for i in range(len(names))]
        W.note(f"{name}: closed during {what} (24 of 24, {place.by_menu} of {tries} by the menu's Close): gone in {W.ms(took)}; step by step, medians: {told(middle)}")
        W.note(f"{name}: the longest during {what}: " + "; ".join(f"{t:.0f} ms ({told(row)})" for t, row in sorted(zip(took, steps), key=lambda x: -x[0])[:4]))
        late = [f"{t:.0f} ms during {what}" for t in took if t >= 1000]
        # A machine that stands still for a second (the Intel one of run 51885391400: 1 of 24 took
        # 2448 ms, in which even the menu took 972 to say what was chosen, and the ended process
        # 396 to go): one such is no fault if none of 24 more is.
        if len(late) == 1 and rounds.count(what) == 1:
            rounds.append(what)
            W.note(f"{name}: {late[0]}: 24 times more")
        else:
            slow += late
    W.must(not slow, f"closing took {', '.join(slow)}")


def closed_in_a_save(place, name):
    """A save runs: Quit and Close ask, as on Windows; then each of the three answers."""
    if not PANELS or not place.hand.works:
        return W.note(f"{name}: left out: {'macOS lets nobody press a key here' if PANELS else 'no file panel'}")
    folder, did = W.TMP + "/saves", []
    W.tiff(W.TMP + "/big.tif", 12000, 9000, "big")
    for quit_, answer in [(True, "keep"), (False, "keep"), (True, "stop"), (False, "stop"), (True, "finish"), (False, "finish")]:
        shutil.rmtree(folder, ignore_errors=True)
        os.makedirs(folder)
        os.link(W.TMP + "/big.tif", folder + "/big.tif")
        with opened(place, folder + "/big.tif", size=W.SIZE) as v:
            v.shows("big.tif", 60)
            W.wait("it to be in front", lambda: v.numbers()[3])
            v.choose("Save as\u2026")
            v.panel()
            time.sleep(1)
            place.hand.key("Return")
            W.wait("it to go", lambda: v.numbers()[2] == 0)
            v.until("the save", lambda s: "Saving" in s["msg"])
            v.choose(f"Quit {NAME}") if quit_ else v.choose("Close")
            W.wait("the question", lambda: v.numbers()[1] > 0)
            if answer == "keep":
                time.sleep(0.3)
                run("screencapture", "-x", os.path.join(W.A.out, f"{name}-question.png"))
                v.press("Escape")
                W.wait("it to go", lambda: v.numbers()[1] == 0)
                time.sleep(0.3)
                W.must(v.p.poll() is None, "it was closed all the same")
                v.until("the save to end", lambda s: "Saving" not in s["msg"], 60)
                v.choose(f"Quit {NAME}") if quit_ else v.choose("Close")
                v.ended()
            else:
                # ("Keep the window open" has the keyboard; the next is "Finish", then "Stop".)
                for _ in range(1 if answer == "finish" else 2):
                    v.press("Tab")
                since = time.time()
                v.press("Space")
                took = v.ended(60, since)
            files = sorted(os.listdir(folder))
            W.must((len(files) == 2) == (answer != "stop"), f"{answer}: the folder has {files}")
            did.append(f"{'Quit' if quit_ else 'Close'}, {answer}" + (f": gone in {took:.0f} ms" if answer != "keep" else ""))
    W.note(f"{name}: during a save: {'; '.join(did)}")
    # A file from Finder with the save panel up, and one while the save runs: neither is lost.
    for when in ("the panel is up", "the save runs", "both"):
        shutil.rmtree(folder)
        os.makedirs(folder)
        os.link(W.TMP + "/big.tif", folder + "/big.tif")
        with opened(place, folder + "/big.tif", size=W.SIZE) as v:
            v.shows("big.tif", 60)
            W.wait("it to be in front", lambda: v.numbers()[3])
            v.choose("Save as\u2026")
            v.panel()
            time.sleep(1)

            def waits(file):
                give(W.picture(file))
                time.sleep(0.3)
                s = v.state()
                W.must(s["store"]["path"].endswith("/big.tif") and s["pending_path"] is None, f"{when}: it was opened at once: {s['store']}")
            if when != "the save runs":
                waits("1.jpg")
                W.must(v.numbers()[2] > 0, "the save panel has gone")
                W.wait("it to be in front", lambda: v.numbers()[3])
            if when == "the panel is up":
                # (Cancelled: then the picture comes, too.)
                v.mac("refuse")
            else:
                place.hand.key("Return")
                W.wait("it to go", lambda: v.numbers()[2] == 0)
                v.until("the save", lambda s: "Saving" in s["msg"])
                waits("2.jpg")
                W.must("Saving" in v.state()["msg"], "the save was over before the file was given")
            last = "1.jpg" if when == "the panel is up" else "2.jpg"
            v.shows(last, 60)
            files = sorted(os.listdir(folder))
            W.must(len(files) == (1 if when == "the panel is up" else 2), f"{when}: the folder has {files}")
            v.choose("Close")
            v.ended()
    W.note(f"{name}: a file from Finder with the save panel up, one during a save, and one of each were shown when that was over")


def first_words(place, name, times=12):
    """From the program's start to its first words and its first picture on the screen, with
    the font asked for at once (`mac_text::warm`) and without, in turns."""
    runs = {}
    for i in range(times):
        for warm in (True, False):
            for file in (None, "1.jpg"):
                trace = tempfile.mktemp(dir=W.TMP)
                with W.Viewer(place, *([W.picture(file)] if file else []), trace=trace, DFV_TEST_NO_WARM=None if warm else "1") as v:
                    asked, had, drawn, shown = W.wait("its words", lambda: (m := v.mac())[7] and m[4:], 40)
                    if file:
                        v.shows(file, 40)
                    v.close()
                steps, _ = W.steps_of(trace)
                all_ = runs.setdefault((file, warm), [])
                all_.append({"words on the screen": shown - v.started, "the font": had - asked, "font and words": drawn - asked,
                             "main": steps["main"] - v.started, "its window": steps["created"] - v.started, "first picture": steps["first_paint"] - v.started if file else 0})
    for (file, warm), all_ in runs.items():
        line = ", ".join(f"{k} {statistics.median(r[k] for r in all_) * 1e3:.2f} (to {max(r[k] for r in all_) * 1e3:.2f})" for k in all_[0] if all_[0][k])
        W.note(f"{name}: {file or 'no picture'}, {'warm()' if warm else 'without it'}: {line} ms ({len(all_)} times)")


def leaked(out):
    """What `leaks` lists: how many of AppKit's own connections to com.apple.linkd (AppIntents
    makes and forgets them: each program with a window has them), every other thing that
    nobody holds, with where it was asked for, and how many leaks that is together."""
    known, unknown, all_ = 0, [], 0
    # (By the place each was asked for, if that was noted: "STACK OF 2 INSTANCES OF ...", the
    # calls, "====", then the things, each with all it holds, indented further.)
    for part in re.split(r"\n(?=STACK OF )", out[out.find("total leaked bytes"):].split("\nBinary Images:")[0]):
        stack = part.split("\n====")[0] if part.startswith("STACK OF ") else "(no stack)"
        for root in re.split(r"\n(?= {4,6}\d+ \()", part)[1:]:
            head = root.split("\n")[0]
            if "<< TOTAL >>" in head:
                continue
            all_ += int(head.split()[0])
            if re.match(r" *\d+ \([^)]*\) ROOT CYCLE: <NSXPCConnection 0x[0-9a-f]+> .*Connection: \"com\.apple\.linkd\.", head):
                known += 1
            else:
                unknown.append(root[:1500] + "\n" + stack[:4000])
    return known, unknown, all_


def leaks(place, name):
    """What `leaks` finds after a long life, of everything, and whether each round holds more. Three
    times: with where each thing was asked for noted, as it is, and after a start alone."""
    wrong = []
    for how, rounds, logged in (("its places noted", 6, "1"), ("as it is", 3, None), ("a start alone", 0, None)):
        r = random.Random(W.A.seed)
        held = []
        with W.Viewer(place, *([W.picture("1.jpg")] if rounds else []), MallocStackLogging=logged) as v:
            v.shows("1.jpg", 40) if rounds else v.until("its words", lambda s: s["text_ready"], 40)
            for _ in range(rounds):
                a_round(v, r)
                held.append((v.ask("memory")["private"] / 1e6, v.threads()))
            time.sleep(1)
            out = run("leaks", str(v.pid), seconds=300).stdout
            with open(os.path.join(W.A.out, f"{name}-{rounds}.txt"), "w") as f:
                f.write(out)
            found = [line for line in out.split("\n") if "total leaked bytes" in line]
            known, unknown, all_ = leaked(out)
            W.note(f"{name}: {how}: after each of {rounds} rounds: " + ", ".join(f"{m:.0f} MB in {t} threads" for m, t in held) + "; " + "; ".join(found)
                   + f"; {known} connections of the system's own to com.apple.linkd, {len(unknown)} others")
            wakers = 0
            for root in unknown[:4]:
                at = re.search(r"0x[0-9a-f]+", root)
                waker, what = of_what(v.pid, int(at[0], 16)) if at else (False, "?")
                if waker and wakers == 0 and re.match(r" *1 \(16 bytes\) ROOT LEAK: ", root):
                    wakers = 1
                    W.note(f"{name}: {how}: the 16 bytes are no leak but winit's waker, held by its end: {what}")
                else:
                    wrong.append(f"{how}: {root}; in: {what}")
            wrong += [f"{how}: {root}" for root in unknown[4:]]
            # (lldb was at it: the Intel Mac of run 52718171071 had one that answered nothing for two
            # minutes then. How it closes is seen in mac-closed and 200 times in mac-sequences.)
            v.kill() if unknown else v.close()
        W.must(found, f"leaks says nothing: {out[-500:]}")
        W.must(all_ == int(re.search(r": (\d+) leaks? for", found[0])[1]), f"{found}, but only {all_} are in the lists read here")
    W.must(not wrong, "leaked, and not known by name: " + "\n        ".join(wrong))


# Run inside lldb: what is at AT, and who holds the address just behind its 16 bytes.
HOLDERS = """
import struct
target = lldb.debugger.GetSelectedTarget()
process = target.GetProcess()
def read(at, n):
    e = lldb.SBError()
    m = process.ReadMemory(at, n, e)
    return m if e.Success() and m else b""
def name(at):
    a = target.ResolveLoadAddress(at)
    return "%s`%s" % (a.GetModule().GetFileSpec().GetFilename(), a.GetSymbol().GetName())
print("IT IS", *struct.unpack("<2Q", read(AT, 16)))
PIECE = 1 << 20
# (In pieces that overlap: the Intel Mac's small things lie in 512 MB, little of it used.)
for lo, hi in ((max(at - 8, start), min(at + PIECE + 24, end)) for start, end in PLACES for at in range(start, end, PIECE)):
    m, want, i = read(lo, hi - lo), struct.pack("<Q", AT + 16), -1
    while (i := m.find(want, i + 1)) >= 0:
        if i % 8 == 0 and i >= 8 and i + 24 <= len(m):
            version, _, keeps, lets_go = struct.unpack("<4Q", m[i - 8:i + 24])
            print("HELD at %#x version %d | %s | %s" % (lo + i, version, name(keeps), name(lets_go)))
print("ALL READ")
"""


def of_what(pid, address):
    """Whether what lies at an address is winit's waker, and all that was found out about it.

    winit-common's `EventLoopProxy::new` gives the main loop's source `Arc::as_ptr` of a closure that holds
    nothing. That is the address 16 bytes into a block of 16 (its two counts), so just behind it, and
    `leaks`, which looks for pointers into a block, finds nobody who holds it. The source does, once (counts 1
    and 1), with the two functions that count it, both the program's, right behind the pointer
    (CFRunLoopSourceContext: version 0, info, retain, release). Only a thing found to be held so is taken for it."""
    lines = run("vmmap", "-interleaved", str(pid), seconds=120).stdout.split("\n")
    places, region = [], "no region"
    for line in lines:
        at = re.search(r" ([0-9a-f]+)-([0-9a-f]+) ", line)
        if at:
            lo, hi = int(at[1], 16), int(at[2], 16)
            if lo <= address < hi:
                region = " ".join(line.split())
            if line.startswith("MALLOC_") and "rw-/" in line and hi - lo <= 1 << 30:
                places.append((lo, hi))
    script = os.path.join(W.TMP, "holders.py")
    with open(script, "w") as f:
        f.write(f"import lldb\nAT, PLACES = {address:#x}, {places}\n" + HOLDERS)
    said = run("sudo", "-n", "lldb", "-p", str(pid), "--batch", "-o", f"command script import {script}", seconds=300)
    told = re.findall(r"^(?:IT IS|HELD|ALL READ).*$", said.stdout, re.M)
    waker = "IT IS 1 1" in told and any(re.search(r"version 0 \| dfv_app`[^|]* \| dfv_app`", line) for line in told)
    return waker, f"{region}; {'; '.join(told) or (said.stdout + said.stderr)[-1500:]}"


def a_round(v, r):
    for _ in range(5):
        v.key("PageDown")
        v.ask("resize", w=r.randrange(300, 1500), h=r.randrange(200, 900))
        time.sleep(0.1)
        v.ask("second", do="open", w=500, h=320)
        v.key("1")
        time.sleep(0.1)
        v.ask("second", do="close")
        v.key("f")
    if PANELS:
        v.choose("Open\u2026")
        v.panel()
        v.mac("refuse")
        W.wait("it to go", lambda: v.numbers()[2] == 0)
    v.key("F11")
    time.sleep(1.5)
    v.key("F11")
    time.sleep(1.5)
    v.ask("resize", w=W.SIZE[0], h=W.SIZE[1])
    v.until("it to be idle", lambda s: not s["loading"], 30)
    time.sleep(2)


def at_rest(place, name):
    for what in ("1.jpg", None, "full") if FULL else ("1.jpg", None):
        with W.Viewer(place, *([W.picture("1.jpg")] if what else [])) as v:
            v.shows("1.jpg", 40) if what else v.until("its words", lambda s: s["text_ready"], 40)
            if what == "full":
                v.key("F11")
                settled(v, True, "F11")
            last = None
            end = time.time() + 60
            while time.time() < end and (last is None or v.cpu()[0] - last > 3):       # (the next pictures are read ahead)
                last = v.cpu()[0]
                time.sleep(2)
            took = []
            while len(took) < 3 and (not took or min(took) >= 1):   # (now and then something of the system's own runs in it)
                before = v.cpu()[0]
                question = v.cpu()[0] - before                      # (what being asked takes)
                before = v.cpu()[0]
                time.sleep(10)
                took.append(v.cpu()[0] - before - question)
            W.note(f"{name}: with {what or 'no picture'}: {', then '.join(f'{t:.2f}' for t in took)} ms of CPU in 10 s; {v.threads()} threads")
            if min(took) >= 1:
                run("sample", str(v.pid), "5", "-file", os.path.join(W.A.out, f"{name}-{what}.txt"))
                W.faults.append(f"{name}: with {what or 'no picture'} it isn't at rest: {took} ms in 10 s")
            v.close()


def by_hand(place, name):
    """The mouse, where macOS lets this script move it."""
    if not place.hand.works:
        return W.note(f"{name}: macOS doesn't let this script move the mouse: left out")
    with W.Viewer(place, W.picture("1.jpg")) as v:
        v.shows("1.jpg")
        W.wait("it to be in front", lambda: v.numbers()[3])
        x, y, w, h, bar = v.mac("place")
        middle = (x + w // 2, y + h // 2)
        place.move(*middle)
        zoom = v.state()["zoom"]
        place.wheel(3)
        zoomed = v.until("the wheel", lambda s: s["zoom"] > zoom * 1.3)
        place.hand.drag(middle, (middle[0] - 160, middle[1] - 90))
        v.until("the drag", lambda s: abs(s["cx"] - zoomed["cx"]) > 20 and not s["dragging"])
        shows_it(v, name)
        # The keyboard as the user has it, through the window server and AppKit.
        place.hand.key("PageDown")
        v.shows("2.jpg")
        if not FULL:
            v.close()
            return W.note(f"{name}: the wheel, a drag and the keyboard do their work; full screen LEFT OUT")
        place.hand.key("f", COMMAND | CONTROL)
        settled(v, True, "Control+Command+F by hand")
        place.hand.key("f", COMMAND | CONTROL)
        settled(v, False, "Control+Command+F by hand")
        # The green button.
        place.hand.click(x + 62, y + bar // 2)
        try:
            settled(v, True, "the green button", 5)
            run("screencapture", "-x", os.path.join(W.A.out, name + "-green.png"))
            place.move(400, 400)
            v.press("Escape")
            settled(v, False, "Esc")
            W.note(f"{name}: the wheel, a drag and the green button do their work")
        except W.Fault as e:
            run("screencapture", "-x", os.path.join(W.A.out, name + "-green.png"))
            W.note(f"{name}: the wheel and a drag do their work; NOT the green button: {e}")
        v.close()


def tests(window):
    global W, MOST
    W = window
    W.Viewer, W.Mac = viewer(W.Viewer), mac(W.Mac)
    MOST = 3 if os.uname().machine == "x86_64" else 1
    bundle()
    place = W.Mac()
    before = set(crashes())
    W.say("displays:", run("system_profiler", "SPDisplaysDataType").stdout)
    yield "mac", W.on_a_mac
    for name, test in [("mac-bare", bare), ("mac-panels", gives_panels), ("mac-finder", finder), ("mac-names", names), ("mac-menus", menus), ("mac-full", full_screen), ("mac-colours", colours),
                       ("mac-second", seconds), ("mac-save", closed_in_a_save), ("mac-hand", by_hand), ("mac-closed", closed_in_a_load),
                       ("mac-rest", at_rest), ("mac-words", first_words), ("mac-leaks", leaks), ("mac-sequences", W.sequences)]:
        yield name, lambda: test(place, name)

    def none_fell():
        new = [f for f in crashes() if f not in before]
        for f in new[:5]:
            with open(f, errors="replace") as text:
                W.say(f, told(text.read()))
        W.must(not new, f"{len(new)} lives ended in a crash")
    yield "mac-crashes", none_fell
    W.note(f"what macOS wrote in the program's name: {sorted(NSLOG) or 'nothing'}")
    place.end()
