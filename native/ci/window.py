"""The program's own window, on machines nobody sits at (P6-L1): under Xvfb with a window
manager and without one, under weston, and under sway for the scales between 100 and 200%;
on a Mac only that it opens, shows and closes.

    python3 native/ci/window.py PROGRAM [--tests PROGRAM] [--out FOLDER] [--only NAME ...]
                                [--sequences 200] [--seed 1]

`--tests` is dfv_app's own test program: it says what the null window shows. Pictures of
the screen go to `--out`. Linux needs Xvfb, Xephyr, openbox, weston, sway, grim, xclip, xrdb, strace, Pillow,
python-xlib and GTK 3 with its Python side (native.yml installs them). What is measured is
printed; what must hold and doesn't ends it with 1. No window opens on the screen of whoever
runs this: DISPLAY and WAYLAND_DISPLAY are never read.

    python3 native/ci/window.py drag X Y FILE...      (a window that files are dragged from)
"""
import argparse
import concurrent.futures
import faulthandler
import glob
import json
import os
import random
import re
import select
import shutil
import signal
import socket
import statistics
import subprocess
import sys
import tempfile
import threading
import time
import traceback

MAC = sys.platform == "darwin"
if MAC:
    import window_mac
SIZE = (900, 600) if MAC else (1000, 700)    # (GitHub's Mac with an M1 has a screen of 1024 x 768)
SCREEN = (1600, 1000)
MAGENTA = (255, 0, 255)
A = argparse.Namespace()      # the command line
TMP = ""                      # everything made here, a short name: sockets have to fit
PICTURES = ""
faults, notes = [], []


class Fault(Exception):
    pass


def say(*what, sep=" "):
    print(*what, sep=sep, flush=True)


def note(text):
    """What was measured: shown again at the end."""
    notes.append(text)
    say("   ", text)


def must(ok, text):
    if not ok:
        raise Fault(text)


def wait(what, ready, seconds=10.0, step=0.01):
    """What `ready` gives as soon as it is something."""
    end = time.time() + seconds
    while True:
        got = ready()
        if got:
            return got
        if time.time() > end:
            raise Fault(f"waited {seconds} s for {what}")
        time.sleep(step)


def ms(values):
    v = sorted(values)
    return f"median {statistics.median(v):.1f} ms ({v[0]:.1f} to {v[-1]:.1f}, {len(v)} times)"


# ---------------------------------------------------------------- pictures

def tiff(path, w, h, seed):
    """Coloured tiles with grain and a white diagonal, uncompressed."""
    r = random.Random(seed)
    grain = [bytes(r.randrange(9) for _ in range(3 * w)) for _ in range(12)]
    header = b"II*\0" + (8).to_bytes(4, "little")
    fields = [(256, 4, 1, w), (257, 4, 1, h), (258, 3, 1, 8), (259, 3, 1, 1), (262, 3, 1, 2), (273, 4, 1, 0),
              (277, 3, 1, 3), (278, 4, 1, h), (279, 4, 1, 3 * w * h)]
    start = 8 + 2 + 12 * len(fields) + 4
    fields[5] = (273, 4, 1, start)
    ifd = len(fields).to_bytes(2, "little") + b"".join(
        t.to_bytes(2, "little") + k.to_bytes(2, "little") + n.to_bytes(4, "little") + v.to_bytes(4, "little") for t, k, n, v in fields) + bytes(4)
    with open(path, "wb") as f:
        f.write(header + ifd)
        for tile in range(0, h, 250):
            colours = [bytes(r.randrange(20, 230) for _ in range(3)) for _ in range(w // 250 + 1)]
            base = b"".join(c * 250 for c in colours)[:3 * w]
            whole = int.from_bytes(base, "little")
            rows = [(whole + int.from_bytes(g, "little")).to_bytes(3 * w + 1, "little")[:3 * w] for g in grain]
            for y in range(tile, min(tile + 250, h)):
                row = rows[r.randrange(12)]
                x = y * w // h
                f.write(row[:3 * x] + b"\xff" * min(60, 3 * (w - x)) + row[3 * x + 60:])


def make_pictures():
    for name, w, h in [("1.jpg", 6000, 4000), ("2.jpg", 4000, 6000), ("3.jpg", 5000, 3000), ("4.jpg", 2400, 1600),
                       ("away/drop.jpg", 3000, 3000), ("big/big.png", 12000, 9000)]:
        to = os.path.join(PICTURES, name)
        os.makedirs(os.path.dirname(to), exist_ok=True)
        tiff(TMP + "/made.tif", w, h, name)
        subprocess.run([A.program, "convert", TMP + "/made.tif", to], check=True, stdout=subprocess.DEVNULL, timeout=120)
    os.remove(TMP + "/made.tif")


def picture(name):
    return os.path.join(PICTURES, name)


# ---------------------------------------------------------------- the program

class Viewer:
    """The program, running where `place` is; asked through its test socket (testctl.rs)."""
    fine = ()                                                       # what others may say in its name
    patience = 20                                                   # s it may take to answer

    def __init__(self, place, *files, test=True, trace=None, size=SIZE, before=(), **more):
        env = {**place.env, "DFV_NO_FADE": "1"}
        if test:
            env |= {"DFV_TEST": "1"} | ({"DFV_TEST_SIZE": f"{size[0]}x{size[1]}"} if size else {})
        if trace:
            env["DFV_TRACE"] = trace
        env = {k: v for k, v in {**env, **more}.items() if v is not None}
        self.said = tempfile.TemporaryFile(dir=TMP)
        self.asked, self.sock, self.place = None, None, place
        self.runtime = env["XDG_RUNTIME_DIR"]
        self.started = time.time()
        self.p = subprocess.Popen([*before, A.program, *files], env=env, stdin=subprocess.DEVNULL, stdout=self.said, stderr=self.said)

    @property
    def pid(self):
        return self.p.pid

    def connect(self):
        s = socket.socket(socket.AF_UNIX)
        s.settimeout(self.patience)
        try:
            s.connect(f"{self.runtime}/dfv-test-{self.pid}.sock")
        except OSError:
            s.close()
            self.fell()
            must(self.p.poll() is None, f"it ended by itself: code {self.p.poll()}, {self.words()!r}")
            return None
        return s.makefile("rwb")

    def ask(self, op, **more):
        if self.sock is None:
            try:
                self.sock = wait("its test socket", self.connect, step=0.002)
            except Fault as e:
                raise Fault(f"{e}; {self.stuck()}" if self.p.poll() is None else str(e)) from None
        try:
            self.sock.write(json.dumps({"op": op, **more}).encode() + b"\n")
            self.sock.flush()
            line = self.sock.readline()
        except ConnectionError:                                     # (it is gone)
            line = b""
        if op == "close":                                           # (gone before it could say so)
            return None
        if not line:
            time.sleep(0.5)
            self.fell()
        must(line, f"no answer to {op}: code {self.p.poll()}, {self.words()!r}")
        return json.loads(line)

    def state(self):
        return self.ask("state")

    def key(self, name, **mods):
        return self.ask("key", text=name, **mods)

    def pictures(self):
        """How many it has shown, when it handed over the last one, and whether the
        system has it in full screen (the state says what the viewer has asked for)."""
        return self.ask("pictures")["ok"]

    def until(self, what, ready, seconds=15.0):
        """Its state as soon as `ready(state)`."""
        last = {}

        def look():
            last.update(s=self.state())
            return last["s"] if ready(last["s"]) else None
        try:
            return wait(what, look, seconds)
        except Fault as e:
            s = {k: v for k, v in last.get("s", {}).items() if k in ("client", "dpi", "loading", "complete", "store", "loaded_note", "fallback_now", "full_screen", "zoom")}
            raise Fault(f"{e}; {json.dumps(s)}") from None

    def shows(self, name, seconds=15.0):
        """Wait until it shows this picture, whole."""
        def ready(s):
            return (s["store"] and s["store"]["path"].endswith("/" + name) and s["complete"] and not s["loading"]
                    and s["fallback_now"] == 0 and s["pending_path"] is None)
        return self.until(name, ready, seconds)

    def dump(self):
        from PIL import Image
        d = self.ask("dump", overlay=True)
        with open(d["path"], "rb") as f:
            pixels = f.read()
        os.remove(d["path"])
        return Image.frombytes("RGB", (d["width"], d["height"]), pixels, "raw", "BGRX")

    def words(self):
        if not self.said.closed:                                    # (else what it said last)
            self.said.seek(0)
            self.last = self.said.read().decode(errors="replace").strip()
        return self.last

    def fell(self):
        """A signal ended it: where, by the core it left (native.yml has the system keep one)."""
        code = self.p.poll()
        cores = glob.glob(f"/tmp/core.*.{self.pid}") if code is not None and code < 0 else []
        if not cores or not shutil.which("gdb"):
            return
        r = subprocess.run(["gdb", "-q", "-batch", A.program, cores[0], "-ex", "x/12i $pc-24", "-ex", "info registers", "-ex", "bt 40",
                            "-ex", "info sharedlibrary", "-ex", "thread apply all bt 25"], capture_output=True, text=True, timeout=120)
        with open(os.path.join(A.out, f"fell-{self.pid}.txt"), "w") as f:
            f.write(f"code {code}, {self.p.args}\n{r.stdout}\n{r.stderr}")
        say(f"   signal {-code}:", r.stdout[:9000], r.stderr[-500:])
        os.remove(cores[0])

    def threads(self):
        return len(os.listdir(f"/proc/{self.pid}/task"))

    def cpu(self):
        """ms its threads have run so far, and how often they were woken."""
        run = woken = 0
        for t in glob.glob(f"/proc/{self.pid}/task/*"):
            with open(t + "/schedstat") as f:
                run += int(f.read().split()[0])
            with open(t + "/status") as f:
                woken += int(re.search(r"^voluntary_ctxt_switches:\s*(\d+)", f.read(), re.M)[1])
        return run / 1e6, woken

    def ended(self, seconds=5.0, since=None, well=lambda code, words: code == 0 and not words):
        """ms until the program was gone, which must be in order."""
        since = since or time.time()
        try:
            if self.p.returncode is None and hasattr(os, "pidfd_open"):
                # (Python's own waiting only looks now and then: after 16, 32, 64 ms.)
                end = os.pidfd_open(self.pid)
                select.select([end], [], [], seconds)
                os.close(end)
                gone = time.time()
                code = self.p.wait(0.5)
            else:
                code = self.p.wait(seconds)
                gone = time.time()
        except subprocess.TimeoutExpired:
            text = self.stack()
            self.kill()
            raise Fault(f"it hangs: {seconds} s after it was closed it runs on; {text}") from None
        took = (gone - since) * 1e3
        self.fell()
        words = "\n".join(w for w in self.words().split("\n") if w not in self.fine)
        self.said.close()
        must(well(code, words), f"it ended with {code} and says {words!r}")
        return took

    def stack(self):
        out = []
        for t in glob.glob(f"/proc/{self.pid}/task/*"):
            try:
                with open(t + "/comm") as c, open(t + "/wchan") as w:
                    out.append(f"{c.read().strip()} in {w.read().strip()}")
            except OSError:
                pass
        return ", ".join(out)

    def stuck(self):
        """What it and the screen are doing, when it says nothing."""
        say("   it says nothing:", self.words() or "(no words)", "\n     ", self.stack())
        if self.place.wayland is False:
            say("      the screen's windows:", *self.place.tree(), sep="\n        ")
            keep(self.place.shot(), f"stuck-{self.pid}")
        if not MAC and shutil.which("gdb"):
            r = subprocess.run(["sudo", "-n", "gdb", "-q", "-batch", "-p", str(self.pid), "-ex", "info sharedlibrary", "-ex", "thread apply all bt 25"],
                               capture_output=True, text=True, timeout=120)
            say(r.stdout[-9000:], r.stderr[-500:])
        # Is it only asleep? Something new on the screen wakes it.
        if self.place.wayland is False:
            self.place.root.warp_pointer(self.place.size[0] // 2, self.place.size[1] // 2)
            self.place.d.sync()
            time.sleep(1)
            say("      after the pointer has moved:", "it is there" if self.connect() else "nothing either")
            self.place.root.warp_pointer(self.place.size[0] - 3, self.place.size[1] - 3)
            self.place.d.sync()
        return self.stack()

    def close(self, seconds=5.0):
        since = time.time()
        self.ask("close")
        return self.ended(seconds, since)

    def kill(self):
        if self.p.poll() is None:
            self.p.kill()
            self.p.wait()

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.kill()


# ---------------------------------------------------------------- screens

class Place:
    """Where windows are, and what a program is told of it."""
    wayland = False

    def __init__(self):
        self.running = []
        self.home = tempfile.mkdtemp(dir=TMP)
        self.run = tempfile.mkdtemp(dir=TMP)
        os.chmod(self.run, 0o700)
        self.env = {"PATH": os.environ["PATH"], "HOME": self.home, "XDG_RUNTIME_DIR": self.run, "LANG": "C.UTF-8"}

    def start(self, *what, **more):
        log = open(os.path.join(A.out, os.path.basename(what[0]) + f"-{len(self.running)}-{os.path.basename(self.run)}.log"), "wb")
        p = subprocess.Popen(what, env={**self.env, **more}, stdin=subprocess.DEVNULL, stdout=log, stderr=log, cwd=self.home)
        self.running.append(p)
        return p

    def end(self):
        for p in reversed(self.running):
            if p.poll() is None:
                p.terminate()
                try:
                    p.wait(5)
                except subprocess.TimeoutExpired:
                    p.kill()

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.end()


class X(Place):
    """An X server of its own, with openbox if `manager`; `turned`: its screen stands
    upright (Xephyr's, in a window of another server: Xvfb can't turn)."""

    def __init__(self, size=SCREEN, manager=True, turned=False):
        super().__init__()
        from Xlib import display, error
        self.under = X(size, manager=False) if turned else None
        what = ["Xephyr", "-screen", f"{size[0]}x{size[1]}"] if turned else ["Xvfb", "-screen", "0", f"{size[0]}x{size[1]}x24"]
        r, w = os.pipe()
        log = open(os.path.join(A.out, what[0].lower() + ".log"), "ab")
        self.running.append(subprocess.Popen(
            [*what, "-displayfd", str(w), "-dpi", "96", "-nolisten", "tcp", "-noreset"],
            pass_fds=[w], stdin=subprocess.DEVNULL, stdout=log, stderr=log, env=self.under.env if turned else self.env))
        os.close(w)
        # (It writes the number and the end of the line apart, and ends if nobody reads that.)
        with open(r) as said:
            number = said.readline().strip()
        must(number, f"{what[0]} doesn't start")
        self.env["DISPLAY"] = ":" + number
        self.size, self.manager, self.one = size, manager, threading.Lock()

        def connect():
            try:
                return display.Display(self.env["DISPLAY"])
            except error.DisplayError:                              # (refused, once on a slow machine)
                return None
        self.d = wait("the X server", connect, 5, 0.05)
        self.root = self.d.screen().root
        if turned:
            subprocess.run(["xrandr", "-o", "left"], env=self.env, check=True, timeout=10)
            self.size = size[::-1]
            wait("the screen to stand upright", lambda: (g := self.root.get_geometry()).height == size[0] and g.width == size[1], 5)
        self.inside = (0, 0)
        if manager:
            self.start("openbox")
            wait("openbox", lambda: self.root.get_full_property(self.d.intern_atom("_NET_SUPPORTING_WM_CHECK"), 0))

    def end(self):
        super().end()
        if self.under:
            self.under.end()

    def shot(self):
        from PIL import Image
        w, h = self.size
        data = self.root.get_image(0, 0, w, h, 2, 0xffffffff).data
        return Image.frombytes("RGB", (w, h), data, "raw", "BGRX")

    def tree(self):
        """Every window there is, two deep."""
        out = []

        def look(w, depth):
            try:
                a, g = w.get_attributes(), w.get_geometry()
                state = w.get_full_property(self.d.intern_atom("WM_STATE"), 0)
                out.append("  " * depth + f"{w.id:#x} {g.width}x{g.height} at {g.x},{g.y} {('unmapped', 'not to be seen', 'seen')[a.map_state]} "
                           f"{w.get_wm_name()!r} WM_STATE {list(state.value) if state else None}")
                for c in w.query_tree().children if depth < 3 else ():
                    look(c, depth + 1)
            except Exception as e:                                  # (gone meanwhile)
                out.append(f"{w.id:#x}: {type(e).__name__}")
        look(self.root, 0)
        return out

    def windows(self, pid):
        """The program's windows that are on the screen."""
        found, name = [], self.d.intern_atom("_NET_WM_PID")

        def look(w, depth):
            try:
                p = w.get_full_property(name, 0)
                if p and p.value[0] == pid and w.get_attributes().map_state == 2:
                    found.append(w)
                elif depth < 4:
                    for c in w.query_tree().children:
                        look(c, depth + 1)
            except Exception:                                       # (gone meanwhile)
                pass
        look(self.root, 0)
        return found

    def at(self, v, want, shot):
        """Where its client area is, of the size of `want`."""
        for w in self.windows(v.pid):
            g, p = w.get_geometry(), self.root.translate_coords(w, 0, 0)
            if (g.width, g.height) == want.size:
                return (p.x, p.y)
        return None

    def tell(self, window, kind, *data):
        """A client message: to the window, or about it to the window manager."""
        from Xlib import X as C
        from Xlib.protocol import event
        to_root = kind != "WM_PROTOCOLS"
        e = event.ClientMessage(window=window, client_type=self.d.intern_atom(kind), data=(32, [*data, 0, 0, 0, 0][:5]))
        (self.root if to_root else window).send_event(e, event_mask=(C.SubstructureRedirectMask | C.SubstructureNotifyMask) if to_root else 0)
        self.d.sync()

    def press_close(self, v):
        """As its close button does."""
        self.tell(wait("its window", lambda: self.windows(v.pid), 5, 0.002)[0], "WM_PROTOCOLS", self.d.intern_atom("WM_DELETE_WINDOW"), 0)

    # The user's hand.
    def fake(self, kind, detail=0, x=0, y=0):
        from Xlib.ext import xtest
        with self.one:                                              # (that library is one thread's)
            xtest.fake_input(self.d, kind, detail, x=x, y=y)
            self.d.sync()

    def move(self, x, y):
        self.fake(6, x=int(x) + self.inside[0], y=int(y) + self.inside[1])

    def button(self, n, down):
        self.fake(4 if down else 5, n)

    def click(self, x, y, times=1):
        self.move(x, y)
        time.sleep(0.03)
        for _ in range(times):
            self.button(1, True)
            time.sleep(0.02)
            self.button(1, False)
            time.sleep(0.04)

    def drag(self, start, end, steps=12):
        self.move(*start)
        time.sleep(0.05)
        self.button(1, True)
        for i in range(1, steps + 1):
            time.sleep(0.02)
            self.move(*(start[k] + (end[k] - start[k]) * i / steps for k in (0, 1)))
        time.sleep(0.05)
        self.button(1, False)

    def wheel(self, turns):
        for _ in range(abs(turns)):
            self.button(4 if turns > 0 else 5, True)
            self.button(4 if turns > 0 else 5, False)

    def code(self, name):
        from Xlib import XK
        # (That list hasn't these.)
        more = {"dead_acute": 0xfe51, "dead_circumflex": 0xfe52, "Cyrillic_ef": 0x6c6, "Cyrillic_yeru": 0x6d9}
        code = self.d.keysym_to_keycode(more.get(name) or XK.string_to_keysym(name))
        must(code, f"no key for {name}")
        return code

    def keys(self, *names, hold=0.0, shift=False, ctrl=False):
        held = [self.code(n) for n, on in (("Shift_L", shift), ("Control_L", ctrl)) if on]
        for h in held:
            self.fake(2, h)
        for name in names:
            code = self.code(name)
            self.fake(2, code)
            time.sleep(hold or 0.01)
            self.fake(3, code)
        for h in reversed(held):
            self.fake(3, h)

    def layout(self, name):
        subprocess.run(["setxkbmap", *name.split()], env=self.env, check=True, timeout=10)
        # (Its own list of keys is an old one now.)
        from Xlib import display
        self.d.close()
        self.d = display.Display(self.env["DISPLAY"])
        self.root = self.d.screen().root


class Weston(Place):
    """weston: without any screen, or with one that is a window of an X server of its
    own, where the hand is a real one to it and its picture can be taken."""
    wayland = True

    def __init__(self, seen=False, scale=1, turned=False):
        super().__init__()
        self.size, self.scale, self.x = SCREEN[::-1] if turned else SCREEN, scale, None
        back = ["--backend=headless"] + (["--transform=rotate-90"] if turned else [])
        if seen:
            self.x = X(manager=False)
            self.env["DISPLAY"] = self.x.env["DISPLAY"]
            back = ["--backend=x11"]
        self.start("weston", *back, "--renderer=pixman", f"--width={SCREEN[0]}", f"--height={SCREEN[1]}", f"--scale={scale}",
                   "--socket=dfv", "--idle-time=0", "--no-config", "--debug")
        self.weston = self.running[-1]
        wait("weston", lambda: os.path.exists(self.run + "/dfv"))
        self.env.pop("DISPLAY", None)
        self.env["WAYLAND_DISPLAY"] = "dfv"
        time.sleep(1.5)                                             # (its desktop fades in)

    def end(self):
        super().end()
        if self.x:
            self.x.end()

    def fell(self):
        """How weston itself went down, if it did."""
        code = self.weston.poll()
        if code is None:
            return None
        for core in sorted(glob.glob(f"/tmp/core.weston.{self.weston.pid}")):
            r = subprocess.run(["gdb", "-q", "-batch", "-ex", "bt 40", "/usr/bin/weston", core], capture_output=True, text=True, timeout=300,
                               env={**os.environ, "DEBUGINFOD_URLS": "https://debuginfod.ubuntu.com"})
            say("   weston went down:\n", r.stdout[-6000:], r.stderr[-500:])
            os.remove(core)
        return f"weston went down with {code}"

    def shot(self):
        from PIL import Image
        if self.x:
            return self.x.shot()
        folder = tempfile.mkdtemp(dir=TMP)
        subprocess.run(["weston-screenshooter"], env=self.env, cwd=folder, check=True, timeout=20, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        return Image.open(glob.glob(folder + "/*.png")[0]).convert("RGB")

    def at(self, v, want, shot):
        """Nobody says where windows are here: a row out of its middle is looked for."""
        (w, h), wide, data = want.size, shot.width, shot.tobytes()
        for y0 in (h // 2, h // 3, h // 4):
            row, i = want.crop((0, y0, w, y0 + 1)).tobytes(), -1
            while (i := data.find(row, i + 1)) >= 0:
                x, y = i // 3 % wide, i // 3 // wide - y0
                if i % 3 == 0 and x + w <= wide and y >= 0 and y + h <= shot.height:
                    return (x, y)
        return None

    def press_close(self, v):
        v.ask("close")

    def __getattr__(self, name):                                    # (the hand)
        if name in ("move", "button", "click", "drag", "wheel", "keys", "code"):
            return getattr(self.x, name)
        raise AttributeError(name)


class Sway(Place):
    """sway, for what weston can't: a screen with a scale between two whole ones."""
    wayland, x = True, None

    def __init__(self, mode, scale, turned=False):
        super().__init__()
        self.size = mode[::-1] if turned else mode
        with open(self.home + "/config", "w") as f:
            f.write(f"output * mode --custom {mode[0]}x{mode[1]} position 0 0 scale {scale} transform {90 if turned else 0}\n"
                    "xwayland disable\ndefault_border none\ndefault_floating_border none\nfor_window [app_id=\"dfv\"] floating enable\n")
        self.start("sway", "-d", "-c", self.home + "/config", WLR_BACKENDS="headless", WLR_LIBINPUT_NO_DEVICES="1", WLR_RENDERER="pixman")

        def socket_of():
            found = [f for f in glob.glob(self.run + "/wayland-*") if not f.endswith(".lock")]
            return found and os.path.basename(found[0])
        self.env["WAYLAND_DISPLAY"] = wait("sway", socket_of)
        time.sleep(0.5)

    def shot(self):
        from PIL import Image
        to = tempfile.mktemp(suffix=".png", dir=TMP)
        subprocess.run(["grim", to], env=self.env, check=True, timeout=20)
        return Image.open(to).convert("RGB")

    at = Weston.at


class Mac(Place):
    pass


def keep(image, name):
    image.save(os.path.join(A.out, name + ".png"))


def same(v, place, name, but=None, seconds=4.0):
    """The screen shows its window as it is in the back buffer, to the pixel (`but`: a
    square around the pointer, which weston draws). Where that is on the screen."""
    from PIL import ImageChops
    end = time.time() + seconds
    while True:
        want, shot = v.dump(), place.shot()
        at = place.at(v, want, shot)
        wrong = "its window isn't found on the screen"
        if at is not None:
            got = shot.crop((*at, at[0] + want.width, at[1] + want.height))
            diff = ImageChops.difference(got, want)
            if but:
                x, y = but[0] - at[0], but[1] - at[1]
                diff.paste((0, 0, 0), (x - 40, y - 40, x + 40, y + 40))
            box = diff.getbbox()
            if box is None:
                keep(shot, name)
                return at
            wrong = f"the screen is another picture than the back buffer in {box}"
        if time.time() > end:
            keep(shot, name + "-FAULT-screen")
            keep(want, name + "-FAULT-wanted")
            raise Fault(f"{name}: {wrong}")
        time.sleep(0.05)


# ---------------------------------------------------------------- what is to hold

def steps_of(path):
    """{step: its time}, and the other lines of a trace."""
    lines = [json.loads(line) for line in open(path, encoding="utf-8")] if os.path.exists(path) else []
    steps = {}
    for line in lines:
        if line.get("trigger") == "steps":
            steps |= {s[0]: s[1] for s in line["steps"]} | {"process_created": line["process_created"], "main": line["main_entered"]}
    return steps, [line for line in lines if line.get("trigger") != "steps"]


def first_picture(place, name, times, before=(), **more):
    """From the start of the program to its first picture: what each part takes."""
    at = None
    with Viewer(place, picture("1.jpg"), **more) as v:                      # (also: its libraries read once)
        v.shows("1.jpg")
        if place.wayland is False:
            time.sleep(0.2)
            want = v.dump()
            at = place.at(v, want, None)
        v.close()
    runs, seen, cpu = [], [], []
    for _ in range(times):
        trace = tempfile.mktemp(dir=TMP)
        with Viewer(place, picture("1.jpg"), trace=trace, before=before, **more) as v:
            if at:
                # The middle of the window, on the screen itself.
                x, y = at[0] + SIZE[0] // 2 + 60, at[1] + SIZE[1] // 2
                blank = b"\0\0\0"
                wait("the picture", lambda: place.root.get_image(x, y, 1, 1, 2, 0xffffffff).data[:3] != blank, step=0.0002)
                seen.append((time.time() - v.started) * 1e3)
            v.until("its first picture", lambda s: s["first_paint_done"])
            v.shows("1.jpg")
            time.sleep(0.1)
            v.close()
        steps, _ = steps_of(trace)
        if "first_paint" in steps:
            runs.append({k: (t - v.started) * 1e3 for k, t in steps.items() if t})
    must(runs, "no trace")
    order = ["main", "ini", "class", "created", "dwm", "first_frame_drawn", "show_begin", "show_end", "first_paint", "published", "loaded"]
    middle = {k: statistics.median(r[k] for r in runs if k in r) for k in order if any(k in r for r in runs)}
    note(f"{name}: first picture {ms([r['first_paint'] for r in runs])}" + (f"; seen on the screen {ms(seen)}" if seen else ""))
    note("    by step: " + ", ".join(f"{k} {t:.1f}" for k, t in middle.items()))
    return middle["first_paint"]


def journey(place, name):
    """What a user does with it, by hand; after each step the screen shows the back buffer."""
    screen, but = place.size, None
    away = (screen[0] - 3, screen[1] - 3)

    def pointer(to):
        nonlocal but
        place.move(*to)
        but = to if place.wayland else None
        time.sleep(0.1)
    pointer(away)
    with Viewer(place, picture("1.jpg")) as v:
        first = v.shows("1.jpg")
        must(tuple(first["client"]) == SIZE, f"its window is {first['client']}")
        x0, y0 = same(v, place, name + "-1-open", but)
        middle = (x0 + SIZE[0] // 2, y0 + SIZE[1] // 2)
        wait("the keyboard", lambda: v.state()["foreground"])
        place.keys("Page_Down")
        v.shows("2.jpg")
        same(v, place, name + "-2-paged", but)
        place.keys("Page_Up", "Page_Up")
        v.shows("4.jpg")
        place.keys("Page_Down")
        zoom = v.shows("1.jpg")["zoom"]
        pointer(middle)
        place.wheel(3)
        # (All three notches, 1.25 each: one still on its way would come into the drag.)
        zoomed = v.until("the wheel", lambda s: abs(s["zoom"] / (zoom * 1.25 ** 3) - 1) < 0.01)
        same(v, place, name + "-3-zoomed", but)
        place.drag(middle, (middle[0] - 160, middle[1] - 90))
        moved = v.until("the drag", lambda s: abs(s["cx"] - zoomed["cx"]) > 20 and abs(s["cy"] - zoomed["cy"]) > 20 and not s["dragging"])
        must(moved["zoom"] == zoomed["zoom"], f"the drag changed the zoom: {zoomed['zoom']} to {moved['zoom']}")
        but = (middle[0] - 160, middle[1] - 90) if place.wayland else None
        same(v, place, name + "-4-moved", but)
        place.keys("1")
        v.until("100%", lambda s: s["zoom"] == 1)
        place.keys("minus")
        v.until("the key -", lambda s: s["zoom"] < 1)
        place.keys("equal")
        v.until("the key +", lambda s: abs(s["zoom"] - 1) < 1e-9)
        place.keys("f")
        v.until("the key F", lambda s: s["fitted"])

        place.keys("F11")
        v.until("full screen", lambda s: tuple(s["client"]) == screen and s["full_screen"])
        pointer(away)
        must(same(v, place, name + "-5-full", but) == (0, 0), "full screen isn't at the corner")
        place.keys("Page_Down")
        v.shows("2.jpg")
        same(v, place, name + "-6-full-paged", but)
        place.keys("Escape")
        v.until("the window again", lambda s: tuple(s["client"]) == SIZE and not s["full_screen"])
        x0, y0 = same(v, place, name + "-7-window-again", but)
        place.click(x0 + SIZE[0] // 2, y0 + SIZE[1] // 2, times=2)
        v.until("the double click", lambda s: s["full_screen"] or not s["fitted"])
        say("    a double click:", {k: v.state()[k] for k in ("full_screen", "fitted", "zoom")})
        if v.state()["full_screen"]:
            place.keys("Escape")
            v.until("the window again", lambda s: tuple(s["client"]) == SIZE)
        pointer(away)
        dropped(place, v, name, same(v, place, name + "-8-before-the-drop", but))
        place.press_close(v)
        note(f"{name}: closed in {v.ended():.0f} ms")


def dropped(place, v, name, at):
    """Files from another program's window (GTK's), dragged and dropped on it by hand."""
    source = place.start(sys.executable, os.path.abspath(__file__), "drag", "20", "20", picture("away/drop.jpg"), picture("away/drop.jpg"),
                         GDK_BACKEND="wayland" if place.wayland else "x11", GTK_THEME="Adwaita", NO_AT_BRIDGE="1")

    def window():
        shot = place.shot()
        i = shot.tobytes().find(bytes(MAGENTA) * 40)
        return (i // 3 % shot.width + 20, i // 3 // shot.width + 20) if i >= 0 else None
    try:
        start = wait("the window files are dragged from", window, 20, 0.1)
        # (To where that window doesn't lie over the viewer's.)
        spots = [(at[0] + SIZE[0] * i // 4, at[1] + SIZE[1] * k // 4) for i in (3, 1) for k in (3, 1)]
        spot = next(s for s in spots if abs(s[0] - start[0] - 60) > 170 or abs(s[1] - start[1] - 60) > 170)
        time.sleep(0.5)
        keep(place.shot(), name + "-8-the-files")
        place.drag(start, spot, steps=25)
        v.shows("drop.jpg", 10)
    except Fault:
        keep(place.shot(), name + "-8-drop-FAULT")
        raise
    finally:
        source.terminate()
        source.wait(5)
    time.sleep(0.3)
    away = (place.size[0] - 3, place.size[1] - 3)
    place.move(*away)
    same(v, place, name + "-9-dropped", away if place.wayland else None)


def into_full(v, place, name):
    """F11, and how long the screen waits for its picture: it is one of its size at once,
    whatever the desktop rounds (400 ms are for one that never answers)."""
    n, since = v.pictures()[0], time.time()
    v.key("F11")
    at = wait("a picture in full screen", lambda: (p := v.pictures())[0] > n and p[1], 3)
    size = v.until("full screen", lambda s: s["full_screen"] and near(s["client"], place.size), 5)["client"]
    took = (at - since) * 1e3
    note(f"{name}: full screen, {size[0]} x {size[1]} pixels, shown after {took:.0f} ms")
    must(took < 300, f"its first picture in full screen took {took:.0f} ms")
    return size


def out_of_full(v, want):
    """F11 again, until the desktop has made the window as large as it was. The state says
    so at once; but a size asked for before the desktop's answer is lost with it, or
    with what sway says after it: the size of the first picture it got, once more. So
    it is waited for until the desktop has said it and no picture has come for 0.3 s."""
    n = v.pictures()[0]
    v.key("F11")
    wait("the end of full screen", lambda: not v.pictures()[2], 5)
    wait("its picture", lambda: v.pictures()[0] > n, 3)
    wait("it to rest", lambda: time.time() - v.pictures()[1] > 0.3, 5)
    v.until("the window again", lambda s: near(s["client"], want) and not s["full_screen"])


def near(a, b, by=2):
    return abs(a[0] - b[0]) <= by and abs(a[1] - b[1]) <= by


def many_sizes(v, w, place, name):
    """As when a corner is dragged: 60 sizes in a quarter of a second. It is seen to grow,
    and has the last size soon after that was told."""
    n = v.pictures()[0]
    first = time.time()
    for i in range(60):
        w.configure(width=600 + 7 * i, height=400 + 5 * i)
        place.d.sync()
        last = time.time()
        time.sleep(0.004)
    during = v.pictures()[0] - n
    v.until("the last of many sizes", lambda s: tuple(s["client"]) == (1013, 695))
    took = (v.pictures()[1] - last) * 1e3
    note(f"{name}: 60 sizes in {(last - first) * 1e3:.0f} ms: {during} pictures meanwhile, the last size shown {took:.0f} ms after it was told")
    must(during >= 5, f"only {during} pictures while its corner was dragged")
    must(took < 200, f"the last size was shown {took:.0f} ms after it was told")


def grown(place, name):
    """Its size and state changed from outside: by the window manager or its title bar."""
    from Xlib import X as C
    place.move(3, 990)
    with Viewer(place, picture("3.jpg")) as v:
        v.shows("3.jpg")
        x0, y0 = same(v, place, name + "-1", (3, 990) if place.wayland else None)
        if place.wayland:
            place.drag((x0 + SIZE[0] + 2, y0 + SIZE[1] + 2), (x0 + SIZE[0] - 140, y0 + SIZE[1] - 90))
            v.until("the drag at its corner", lambda s: s["client"][0] < SIZE[0] - 100 and s["client"][1] < SIZE[1] - 50)
            time.sleep(0.3)
            place.move(3, 990)
            x0, y0 = same(v, place, name + "-2-smaller", (3, 990))
            before = v.state()["client"]
            place.click(x0 + 200, y0 - 15, times=2)
            v.until("the double click on its title bar", lambda s: s["client"][0] > before[0] + 200)
            place.move(3, 990)
            x0, y0 = same(v, place, name + "-3-maximised", (3, 990))
            must(v.state()["maximised"], "it isn't said to be maximised")
            # (weston gives the keyboard to the title bar that was clicked: `keys_after_a_title`.)
            place.click(x0 + 300, y0 + 300)
            place.move(3, 990)
            place.keys("F11")
            v.until("full screen", lambda s: tuple(s["client"]) == place.size)
            place.keys("F11")
            v.until("maximised again", lambda s: s["client"][1] < place.size[1] and s["client"][0] > before[0] + 200)
            x0, y0 = same(v, place, name + "-4-maximised-again", (3, 990))
            w = v.state()["client"][0]
            place.click(x0 + w - 25, y0 - 17)                              # (its own close button)
            note(f"{name}: closed by its title bar in {v.ended():.0f} ms")
            return
        w = place.windows(v.pid)[0]
        for size in [(700, 500), (1201, 803), (333, 222), (900, 640)]:
            w.configure(width=size[0], height=size[1])
            place.d.sync()
            v.until(f"{size}", lambda s: tuple(s["client"]) == size)
            same(v, place, f"{name}-2-{size[0]}x{size[1]}")
        w.configure(x=30, y=60)
        place.d.sync()
        time.sleep(0.2)
        same(v, place, name + "-3-moved")
        many_sizes(v, w, place, name)
        same(v, place, name + "-4-many")
        # Minimised, and paged meanwhile.
        place.tell(w, "WM_CHANGE_STATE", 3)
        wait("it to be minimised", lambda: w.get_attributes().map_state != C.IsViewable)
        v.key("PageDown")
        v.until("paged unseen", lambda s: s["store"] and s["store"]["path"].endswith("/4.jpg") and not s["loading"])
        place.tell(w, "_NET_ACTIVE_WINDOW", 2, 0)
        wait("it to be back", lambda: w.get_attributes().map_state == C.IsViewable)
        v.shows("4.jpg")
        same(v, place, name + "-5-back")
        # Maximised by the window manager, full screen and back.
        both = [place.d.intern_atom(f"_NET_WM_STATE_MAXIMIZED_{k}") for k in ("VERT", "HORZ")]
        place.tell(w, "_NET_WM_STATE", 1, *both, 1)
        big = v.until("maximised", lambda s: s["client"][0] > 1500)["client"]
        same(v, place, name + "-6-maximised")
        v.key("F11")
        v.until("full screen", lambda s: tuple(s["client"]) == place.size)
        same(v, place, name + "-7-full")
        v.key("F11")
        v.until("maximised again", lambda s: s["client"] == big)
        same(v, place, name + "-8-maximised-again")
        place.press_close(v)
        v.ended()


def out_of_sight(place, name):
    """While nobody sees its window the viewer is told that it is (0, 0) large (a film
    rests by that), and its size again when somebody does."""
    def away(how, v):
        since = time.time()
        v.until(how, lambda s: s["client"] == [0, 0], 5)
        told = (time.time() - since) * 1e3
        time.sleep(0.3)
        before = v.cpu()
        time.sleep(1)
        now = v.cpu()
        note(f"{name}: {how}: told after {told:.0f} ms, then {now[0] - before[0]:.2f} ms of CPU and {now[1] - before[1]} wake-ups in 1 s")

    def back(how, v, picture, but=None):
        v.until("back: " + how, lambda s: tuple(s["client"]) == SIZE, 5)
        v.shows(picture)
        same(v, place, name + "-" + how.replace(" ", "-"), but)
    corner = (place.size[0] - 3, place.size[1] - 3)
    place.move(*corner)
    with Viewer(place, picture("1.jpg")) as v:
        v.shows("1.jpg")
        time.sleep(1)                                               # (it reads the next ones ahead)
        if place.wayland:
            x0, y0 = same(v, place, name + "-1", corner)
            place.click(x0 + SIZE[0] - 91, y0 - 17)                 # (the first of its three buttons)
            place.move(*corner)
            time.sleep(0.3)
            must(place.at(v, v.dump(), place.shot()) is None, "it is still to be seen")
            # (weston takes one picture more; the next one it doesn't ask for, as in a film.)
            v.key("PageDown")
            v.shows("2.jpg")
            v.key("PageDown")
            away("minimised, and paged twice then", v)
            tab, held = place.code("Tab"), place.code("Super_L")
            for kind, code in ((2, held), (2, tab), (3, tab), (3, held)):
                place.x.fake(kind, code)
                time.sleep(0.05)
            back("minimised", v, "3.jpg", corner)
            v.close()
            return
        w = place.windows(v.pid)[0]
        place.tell(w, "WM_CHANGE_STATE", 3)
        away("minimised", v)
        v.key("PageDown")
        place.tell(w, "_NET_ACTIVE_WINDOW", 2, 0)
        back("minimised", v, "2.jpg")
        place.tell(place.root, "_NET_CURRENT_DESKTOP", 1, 0)
        away("on another desktop", v)
        place.tell(place.root, "_NET_CURRENT_DESKTOP", 0, 0)
        back("on another desktop", v, "2.jpg")
        over = place.root.create_window(0, 0, *place.size, 0, place.d.screen().root_depth, override_redirect=1, background_pixel=0x336699)
        over.map()
        place.d.sync()
        away("covered", v)
        v.key("PageUp")
        time.sleep(0.5)
        over.destroy()
        place.d.sync()
        back("covered", v, "1.jpg")
        v.close()


def place_kept(place, name):
    """Without the test's size: its own place, kept from one start to the next."""
    with Viewer(place, picture("1.jpg"), size=None) as v:
        s = v.shows("1.jpg")
        same(v, place, name + "-1-its-own-size")
        w = place.windows(v.pid)[0]
        w.configure(x=210, y=130, width=820, height=610)
        place.d.sync()
        v.until("the new size", lambda s: s["client"] == [820, 610])
        time.sleep(0.3)
        was = place.at(v, v.dump(), None)
        place.press_close(v)
        v.ended()
    kept = {f: open(f, encoding="utf-8").read() for f in glob.glob(place.home + "/.config/**/*", recursive=True) if os.path.isfile(f)}
    say("    first size", s["client"], "kept:", kept)
    with Viewer(place, picture("1.jpg"), size=None) as v:
        s = v.shows("1.jpg")
        now = same(v, place, name + "-2-as-it-was")
        must(s["client"] == [820, 610] and now == was, f"it was 820 x 610 at {was} and comes back {s['client']} at {now}")
        both = [place.d.intern_atom(f"_NET_WM_STATE_MAXIMIZED_{k}") for k in ("VERT", "HORZ")]
        place.tell(place.windows(v.pid)[0], "_NET_WM_STATE", 1, *both, 1)
        v.until("maximised", lambda s: s["client"][0] > 1500)
        time.sleep(0.3)
        place.press_close(v)
        v.ended()
    with Viewer(place, picture("1.jpg"), size=None) as v:
        s = v.shows("1.jpg")
        v.until("maximised again", lambda s: s["client"][0] > 1500)
        same(v, place, name + "-3-maximised-as-it-was")
        note(f"{name}: maximised at the start: the first frame was drawn by the {s['first_by']} ({s['first_miss']})")
        place.tell(place.windows(v.pid)[0], "_NET_WM_STATE", 0, *both, 1)
        v.until("its own size again", lambda s: s["client"] == [820, 610])
        place.tell(place.windows(v.pid)[0], "_NET_WM_STATE", 1, *both, 1)
        v.until("maximised once more", lambda s: s["client"][0] > 1500)
        time.sleep(0.3)
        v.close()
    first_picture(place, name + ", maximised", 9, size=None)


def null_window(place, name):
    """The screen shows what the null window of the tests shows, but for the time a load took."""
    from PIL import Image, ImageChops
    must(A.tests, "no --tests")
    for n in ("1.jpg", "4.jpg"):
        out = TMP + "/null.bgrx"
        env = {**place.env, "DFV_PICTURE": picture(n), "DFV_SIZE": f"{SIZE[0]}x{SIZE[1]}", "DFV_OUT": out}
        env.pop("DISPLAY", None)
        r = subprocess.run([A.tests, "--ignored", "--exact", "viewer::os::null_tests::what_it_shows"], env=env, capture_output=True, text=True, timeout=60)
        must(r.returncode == 0 and "1 passed" in r.stdout, f"the null window: {r.stdout[-800:]} {r.stderr[-400:]}")
        want = Image.frombytes("RGB", SIZE, open(out, "rb").read(), "raw", "BGRX")
        with Viewer(place, picture(n)) as v:
            s = v.shows(n)
            at = same(v, place, f"{name}-{n}")
            shot = place.shot()
            got = shot.crop((*at, at[0] + SIZE[0], at[1] + SIZE[1]))
            box = ImageChops.difference(got, want).getbbox()
            top = s["status"][1] if isinstance(s["status"], list) else s["status"]["y"]
            keep(want, f"{name}-{n}-null")
            must(box is None or box[1] >= top, f"{n}: another picture than the null window's in {box}; the status bar begins at {top}")
            note(f"{name}: {n} on the screen equals the null window's picture, " + ("all of it" if box is None else f"but for the status bar's words in {box}"))
            v.close()


def at_rest(place, name):
    for what in ("1.jpg", None):
        with Viewer(place, *([picture(what)] if what else [])) as v:
            if what:
                v.shows(what)
            v.ask("sync")
            time.sleep(3)                                           # (the next pictures are read ahead)
            before = v.cpu()
            time.sleep(10)
            after = v.cpu()
            note(f"{name}: at rest with {what or 'no picture'}: {after[0] - before[0]:.2f} ms of CPU and {after[1] - before[1]} wake-ups in 10 s, {v.threads()} threads")
            must(after[0] - before[0] < 10, "it isn't at rest")
            v.close()


def closed_in_a_load(place, name, most=300):
    took, r, dead = [], random.Random(A.seed), 0
    for i in range(24):
        with Viewer(place, picture(["big/big.png", "1.jpg", "2.jpg"][i % 3])) as v:
            v.until("its window", lambda s: s["window_shown"])
            time.sleep(r.random() * 0.15)
            dead += v.state()["loading"]
            since = time.time()
            place.press_close(v)
            took.append(v.ended(5, since))
    note(f"{name}: closed during a load ({dead} of 24 were loading): gone in {ms(took)}")
    must(max(took) < most, f"closing took {max(took):.0f} ms")


def starts(place, name, times=600):
    """Started again and again, three at a time, while the wheel turns over the window that
    is only coming: once in some thousand lives a signal ended one there (on ARM)."""
    def one(seed):
        r = random.Random(seed)
        size = (637, 274) if r.random() < 0.5 else (r.randrange(200, 1500), r.randrange(150, 900))
        with Viewer(place, picture(r.choice(["2.jpg", "2.jpg", "1.jpg", "4.jpg"])), size=size) as v:
            end = time.time() + r.random() * 0.12
            while time.time() < end:
                place.move(r.randrange(1500), r.randrange(900))
                place.wheel(r.choice([-4, -1, 1, 3]))
                time.sleep(r.random() * 0.03)
            v.key("PageDown")
            v.close()

    wrong = []
    with concurrent.futures.ThreadPoolExecutor(3) as pool:
        for f in [pool.submit(one, A.seed * 100000 + i) for i in range(times)]:
            try:
                f.result()
            except Exception as e:
                wrong.append(str(e))
    note(f"{name}: {times - len(wrong)} of {times} starts under a turning wheel ended in order")
    must(not wrong, f"{len(wrong)} starts failed: " + "\n        ".join(wrong[:12]))


def sequence(place, seed, most):
    """One random life of the program. `most`: the threads it may have when it is idle."""
    r = random.Random(seed)
    done = []
    file = r.choice([picture("1.jpg"), picture("2.jpg"), picture("3.jpg"), picture("4.jpg"), picture("big/big.png"), picture("none.jpg"), None])
    size = (r.randrange(200, 1500), r.randrange(150, 900))
    with Viewer(place, *([file] if file else []), size=size) as v:
        try:
            for _ in range(r.randrange(3, 12)):
                what = r.choice(["open", "page", "page", "page", "zoom", "view", "resize", "resize", "full", "wheel", "pointer", "dpi", "nothing"])
                done.append(what)
                if what == "open":
                    v.ask("open", path=picture(r.choice(["1.jpg", "2.jpg", "4.jpg", "big/big.png", "away/drop.jpg", "none.jpg"])))
                elif what == "page":
                    v.key(r.choice(["Right", "Left", "PageDown", "PageUp", " "]))
                elif what == "zoom":
                    v.key(r.choice(["1", "f", "+", "-"]))
                elif what == "view":
                    v.ask("view", zoom=r.choice([0.05, 0.3, 1, 7.5]), dx=r.randrange(-900, 900), dy=r.randrange(-900, 900))
                elif what == "resize":
                    v.ask("resize", w=r.randrange(80, 1590), h=r.randrange(60, 990))
                elif what == "full":
                    v.key("F11")
                elif what == "wheel" and not place.wayland:
                    place.move(r.randrange(1500), r.randrange(900))
                    place.wheel(r.choice([-4, -1, 1, 3]))
                elif what == "pointer":
                    v.ask("pointer", x=r.randrange(1500), y=r.randrange(900))
                elif what == "dpi":
                    v.ask("dpi_changed", dpi=r.choice([96, 120, 144, 192]))
                if r.random() < 0.6:
                    time.sleep(r.random() * 0.08)
            left = None
            if r.random() < 0.5:
                done.append("settle")
                v.until("it to be idle", lambda s: not s["loading"], 30)
                wait("its threads to end", lambda: v.threads() <= most, 20, 0.05)
                left = v.threads()
            done.append("close")
            return v.close(), left, seed, " ".join(done)
        except Exception as e:
            alive = v.p.poll()
            raise Fault(f"sequence {seed} ({' '.join(done)}): {e}; code {alive}; {v.threads() if alive is None else 0} threads: {v.stack()}; {v.words()!r}") from None


def sequences(place, name):
    with Viewer(place, picture("1.jpg")) as v:
        v.shows("1.jpg")
        v.key("PageDown")
        v.shows("2.jpg")
        v.key("1")
        time.sleep(2)
        most = v.threads()
        v.close()
    took, left, wrong, each = [], [], [], []
    with concurrent.futures.ThreadPoolExecutor(3) as pool:
        for f in [pool.submit(sequence, place, A.seed * 1000 + i, most + 2) for i in range(A.sequences)]:
            if len(wrong) >= 5:
                f.cancel()
                continue
            try:
                t, n, seed, done = f.result()
                took.append(t)
                each.append((t, seed, done))
                left += [n] if n else []
            except Exception as e:
                wrong.append(str(e))
    note(f"{name}: {len(took)} of {A.sequences} random sequences ended in order; closing took {ms(took)}; threads when idle: {min(left)} to {max(left)}, after a plain start {most}")
    for t, seed, done in sorted(each, reverse=True)[:5]:
        alone = [sequence(place, seed, most + 2)[0] for _ in range(3)]
        note(f"    closed after {t:.0f} ms with two others at work; alone {', '.join(f'{a:.0f}' for a in alone)}: {done}")
    must(not wrong, f"{len(wrong)} sequences failed: " + "\n        ".join(wrong[:12]))


# libfontconfig's own words where it has no configuration (the viewer has none for it).
NO_FONTCONFIG = "Fontconfig error: Cannot load default config file: No such file: (null)"


def poor(place, name):
    """A system that has little: the window opens all the same, and nothing is said."""
    shut = tempfile.mkdtemp(dir=TMP)
    os.chmod(shut, 0o555)
    if place.wayland and place.x:
        place.move(place.size[0] - 3, place.size[1] - 3)            # (out of the windows' way)
    nothing = tempfile.mkdtemp(dir=TMP)
    cases = {"no D-Bus": {"DBUS_SESSION_BUS_ADDRESS": "unix:path=/nonexistent", "PATH": nothing},
             "no fontconfig": {"FONTCONFIG_FILE": "/nonexistent", "FONTCONFIG_PATH": "/nonexistent", "XDG_DATA_DIRS": nothing},
             "no cursor theme": {"XCURSOR_PATH": nothing, "XCURSOR_THEME": "none-such"},
             "a home folder that can't be written to": {"HOME": shut},
             "no home folder": {"HOME": "/nonexistent"},
             "another language": {"LANG": "de_DE.UTF-8", "LC_ALL": "tr_TR.UTF-8", "XMODIFIERS": "@im=none-such"},
             "nothing at all": {"HOME": "/nonexistent", "LANG": None, "PATH": nothing, "XCURSOR_PATH": nothing, "FONTCONFIG_PATH": "/nonexistent", "XDG_DATA_DIRS": nothing}}
    for what, env in cases.items():
        with Viewer(place, picture("1.jpg"), **env) as v:
            v.fine = [NO_FONTCONFIG] if "FONTCONFIG_PATH" in env else []
            v.shows("1.jpg")
            v.ask("pointer")
            at = same(v, place, name + "-" + what.replace(" ", "-")) if place.wayland is False or place.x else None
            if at and place.wayland is False:
                place.move(at[0] + SIZE[0] - 60, at[1] + SIZE[1] // 2)    # (over the arrow to the next one: a hand)
                time.sleep(0.1)
                place.move(3, 3)
            v.key("PageDown")
            v.shows("2.jpg")
            v.close()
    note(f"{name}: opens, shows, pages and closes with " + ", ".join(cases))


def late_words(place, name):
    """fontconfig answers after a second: the words are drawn anew by themselves, once."""
    folder = tempfile.mkdtemp(dir=TMP)
    late = folder + "/fonts.conf"
    os.mkfifo(late)                                                 # (it reads as soon as somebody writes)
    for what in ("1.jpg", None):
        with Viewer(place, *([picture(what)] if what else []), FONTCONFIG_FILE=late) as v:
            if what:
                v.shows(what)
            else:
                v.until("its window", lambda s: s["window_shown"] and s["first_paint_done"])
            time.sleep(2)
            guess, before = v.dump(), v.pictures()[0]
            with open(os.open(late, os.O_WRONLY | os.O_NONBLOCK), "w") as f:
                f.write(f"<?xml version='1.0'?><fontconfig><dir>/usr/share/fonts</dir><cachedir>{folder}</cachedir>"
                        "<alias binding='strong'><family>sans-serif</family><prefer><family>DejaVu Sans Mono</family></prefer></alias></fontconfig>")
            shown = wait("the words drawn anew", lambda: (n := v.pictures()[0]) > before and n, 10)
            time.sleep(0.5)
            must(v.pictures()[0] - shown <= 1, f"{v.pictures()[0] - before} pictures for one answer")
            now = v.dump()
            other = guess.tobytes() != now.tobytes()
            middle = (100, SIZE[1] // 2 - 30, SIZE[0] - 100, SIZE[1] // 2 + 30)
            must(max(now.crop(middle).convert("L").tobytes()) > 80, "the window's words are gone")
            keep(guess, f"{name}-{'words' if what else 'empty'}-guessed")
            same(v, place, f"{name}-{'words' if what else 'empty'}")
            note(f"{name}: fontconfig's late answer: the words are drawn anew, {'in another font' if other else 'in the same font'}")
            v.close()


def second_window(place, name):
    """A second window: drawn, its keys and its pointer, the clipboard, its end."""
    def heard():
        return v.ask("second")["ok"]

    def typed(end=None, seconds=3.0):
        """The keys it heard until there are `end` of them."""
        got = []

        def more():
            got.extend(heard()["heard"])
            return end is not None and len([e for e in got if e.startswith(("Key", "Pasted"))]) >= end
        try:
            wait("keys", more, seconds)
        except Fault:
            pass
        return [e for e in got if e.startswith(("Key", "Pasted"))]

    def letters(events):
        return "".join(re.findall(r"Char\('(.+?)'\)", " ".join(events)))

    def pasted(event):
        m = re.fullmatch(r'Pasted Some\("(.*)"\)', event)
        return m and m[1]
    with Viewer(place, picture("1.jpg")) as v:
        v.shows("1.jpg")
        place.move(3, 990)
        must("ok" in v.ask("second", do="open", w=400, h=300), "it doesn't open")
        # (Over the picture its colours are known: (x, y, x ^ y).)
        row = b"".join(bytes([x & 255, 150, x ^ 150 & 255]) for x in range(256))

        def find():
            shot = place.shot()
            i = shot.tobytes().find(row)
            return (i // 3 % shot.width, i // 3 // shot.width - 150) if i >= 0 else None
        try:
            x, y = wait("its colours on the screen", find, 5, 0.1)
        except Fault:
            keep(place.shot(), name + "-FAULT")
            raise
        keep(place.shot(), name + "-1-open")
        s = heard()
        must(s["client"] == [400, 300], f"its size is {s['client']}")
        place.click(x + 200, y + 100)
        wait("the keyboard", lambda: heard()["front"])
        got = []
        wait("a click", lambda: got.extend(heard()["heard"]) or any("Press" in e for e in got) or place.click(x + 200, y + 100), 5, 0.2)
        say("    a click:", got)
        must(any(e.startswith("Draw(196, 96, 9, 9)") for e in got) or any(e.startswith("Draw(") and not e.startswith("Draw(0, 0, 400") for e in got),
             "only the square that changed should be drawn again")
        time.sleep(0.2)
        keep(place.shot(), name + "-2-clicked")
        heard()
        place.keys("a", "b", "1", "Left", "Return", "BackSpace", "Tab", "Home", "Delete")
        place.keys("a", shift=True)
        place.keys("z", ctrl=True)
        got = typed(11)
        say("    keys:", got)
        must(letters(got) == "ab1Az" and "ctrl: true" in got[-1] and "Tab" in str(got) and "Enter" in str(got), "other keys than were pressed")
        place.keys("Right", hold=1.0)
        got = typed()
        n = sum("repeat: true" in e for e in got)
        note(f"{name}: a key held for 1 s: {n} repeats")
        must(n >= 5 and "repeat: false" in got[0], f"a held key: {got[:3]}")
        # The clipboard: its own text, then another program's.
        text = "Größe 12 \U0001f600 x"
        must(v.ask("second", do="copy", text=text).get("ok") is True, "nothing can be copied")
        place.keys("v", ctrl=True)
        place.keys("a")
        got = typed(2)
        must(len(got) == 2 and pasted(got[0]) == text and letters(got[1:]) == "a", f"its own text pasted, then an a: {got}")
        if not place.wayland:
            r = subprocess.run(["xclip", "-selection", "clipboard", "-o"], env=place.env, capture_output=True, timeout=10)
            must(r.stdout.decode() == text, f"another program pastes {r.stdout!r}")
            subprocess.run(["xclip", "-selection", "clipboard", "-i"], env=place.env, input=b"from outside", timeout=10,
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            place.keys("v", ctrl=True)
            got = typed(1)
            must([pasted(e) for e in got] == ["from outside"], f"another program's text pasted: {got}")
            # Other layouts.
            for layout, keys, want in [("de", ["z", "y", "odiaeresis", "ssharp"], "zyöß"), ("de", ["dead_acute", "e", "dead_circumflex", "o"], "éô"),
                                       ("ru", ["Cyrillic_ef", "Cyrillic_yeru"], "фы"), ("fr", ["a", "q", "eacute"], "aqé")]:
                place.layout(layout)
                time.sleep(0.3)
                heard()
                place.keys(*keys)
                got = typed(len(want))
                must(letters(got) == want, f"on the {layout} layout {keys} gives {letters(got)!r}, not {want!r}: {got}")
            place.layout("ru")
            time.sleep(0.3)
            heard()
            place.fake(2, place.code("Control_L"))
            place.fake(2, 55)                                               # (the key that is V on a US keyboard)
            place.fake(3, 55)
            place.fake(3, place.code("Control_L"))
            got = typed(1)
            must([pasted(e) for e in got] == ["from outside"], f"Ctrl+V on the Russian layout: {got}")
            place.layout("us")
            note(f"{name}: keys as on their layouts (us, de with dead keys, ru, fr), Ctrl+V on the Russian one; pastes from and into xclip")
        must(v.ask("second", do="close").get("ok") is True, "it doesn't close")
        time.sleep(0.2)
        must(not heard()["open"], "it is still there")
        # A dialog: the window under it hears nothing until it has gone.
        place.move(3, 990)
        x, y = same(v, place, name + "-3-alone", (3, 990) if place.wayland else None)
        must("ok" in v.ask("second", do="dialog", w=300, h=200), "no dialog")
        wait("the dialog", lambda: heard()["client"] == [300, 200] and find(), 5, 0.1)
        keep(place.shot(), name + "-4-dialog")
        place.click(x + 12, y + SIZE[1] - 60, times=2)
        time.sleep(0.5)
        must(v.state()["fitted"], "a double click under the dialog is heard")
        if not place.wayland:
            place.keys("a")
            must(letters(typed(1)) == "a", "the keyboard isn't the dialog's again")
            d = [w for w in place.windows(v.pid) if (g := w.get_geometry()).width == 300 and g.height == 200]
            h = d[0].get_wm_normal_hints()
            must(h.min_width == h.max_width == 300 and h.min_height == h.max_height == 200, f"its size isn't fixed: {h}")
        must(v.ask("second", do="close").get("ok") is True, "the dialog doesn't close")
        time.sleep(0.3)
        place.click(x + 12, y + SIZE[1] - 60, times=2)
        v.until("the double click after the dialog", lambda s: not s["fitted"], 5)
        note(f"{name}: a dialog keeps pointer and keys from the window under it")
        must("ok" in v.ask("second", do="open", w=300, h=200), "it doesn't open again")
        time.sleep(0.3)
        v.close()                                                           # (the viewer's, with the second one open)


def scales(place, name):
    """150% and 200%, by X11's own setting; and changed while it runs."""
    def dpi(n):
        subprocess.run(["xrdb", "-nocpp", "-merge"], input=f"Xft.dpi: {n}\n".encode(), env=place.env, check=True, timeout=10)
    try:
        dpi(144)
        with Viewer(place, picture("1.jpg")) as v:
            s = v.shows("1.jpg")
            must(s["dpi"] == 144, f"Xft.dpi 144: its DPI is {s['dpi']}")
            same(v, place, name + "-150")
            note(f"{name}: at 150% the first frame was drawn by the {s['first_by']} ({s['first_miss']})")
            dpi(192)
            time.sleep(1)
            s = v.state()
            note(f"{name}: Xft.dpi changed from 144 to 192 while it runs: its DPI is {s['dpi']}, its size {s['client']}")
            v.ask("dpi_changed", dpi=192)
            v.shows("1.jpg")
            same(v, place, name + "-200")
            v.close()
    finally:
        dpi(96)


def libraries(place, name):
    with Viewer(place, picture("1.jpg")) as v:
        v.shows("1.jpg")
        v.key("PageDown")
        v.shows("2.jpg")
        maps = open(f"/proc/{v.pid}/maps").read()
        names = sorted({os.path.basename(m) for m in re.findall(r"(/\S+\.so\S*)", maps)})
        note(f"{name}: libraries in the process: {', '.join(names)}")
        s = open(f"/proc/{v.pid}/status").read()
        note(f"{name}: memory with a picture of 24 megapixels: " + ", ".join(" ".join(re.search(rf"^{k}:\s*(.*)$", s, re.M).group(0).split()) for k in ("VmRSS", "RssAnon", "Threads")))
        v.close()
    # What winit takes for granted, missing: words, not a panic.
    folder = tempfile.mkdtemp(dir=TMP)
    lib = "libxkbcommon.so.0" if place.wayland else "libxkbcommon-x11.so.0"
    open(f"{folder}/{lib}", "w").close()
    r = subprocess.run([A.program], env={**place.env, "LD_LIBRARY_PATH": folder}, capture_output=True, text=True, timeout=20)
    must(r.returncode == 5 and r.stderr.count("\n") == 1 and lib in r.stderr, f"without {lib}: code {r.returncode}, {r.stderr!r}")
    note(f"{name}: without {lib}: {r.stderr.strip()}")


def with_its_desktop(name, times=12):
    """It is started while the desktop is still starting itself: the word to show its window
    then goes unheard now and then. Is that so for any window? One of nothing on each server
    says it, shown 0 to 46 ms after openbox is there."""
    took, lost = [], []
    for _ in range(times):
        with X() as place, Viewer(place, picture("1.jpg")) as v:
            v.until("its first picture", lambda s: s["first_paint_done"])
            took.append((time.time() - v.started) * 1e3)
            v.shows("1.jpg")
            v.close()
    note(f"{name}: started with its window manager: its first picture after {ms(took)}")
    for after in range(0, 48, 2):
        with X() as place:
            w = place.root.create_window(50, 50, 200, 100, 0, place.d.screen().root_depth)
            place.d.sync()
            time.sleep(after / 1e3)
            w.map()
            place.d.flush()
            time.sleep(0.5)
            lost += [after] if w.get_attributes().map_state == 0 else []
    note(f"{name}: of 24 windows of nothing {len(lost)} were not there after half a second: shown {lost} ms after openbox")


def lost(name, make, just=None):
    """The screen's server goes away while the window is open. (Wayland's library has a
    word of its own for that; libX11 would have.)"""
    said = []
    with make() as place, Viewer(place, picture("1.jpg")) as v:
        v.shows("1.jpg")
        for p in place.running:
            p.kill()
        took = v.ended(well=lambda code, words: said.append(words) or (code == 1 and "panicked" not in words and just in (None, words)))
    note(f"{name}: gone {took:.0f} ms after the screen's server, and says {said[0]!r}")


def looked_into(place, name, **more):
    """Everything a start asks the system for, into a file to be read."""
    out = os.path.join(A.out, f"{name}.strace")
    with Viewer(place, picture("1.jpg"), before=["strace", "-f", "-r", "-s", "80", "-o", out], **more) as v:
        traced = v.p
        # (Its socket has the program's own number, not strace's. The first child isn't always the program: strace
        # tries on one of its own first what the kernel can do.)
        def its_socket():
            children = open(f"/proc/{traced.pid}/task/{traced.pid}/children").read().split()
            return next(filter(os.path.exists, (f"{v.runtime}/dfv-test-{child}.sock" for child in children)), None)
        runtime = wait("its socket", its_socket, 20)
        os.symlink(runtime, f"{v.runtime}/dfv-test-{traced.pid}.sock")
        v.shows("1.jpg", 30)
        v.ask("close")
        traced.wait(20)
    text = open(out).read()
    note(f"{name}: a start makes {text.count(chr(10))} calls to the system, opens {len(re.findall(r'openat', text))} files, starts {len(re.findall(r'execve(?:.*) = 0$', text, re.M)) - 1} programs")
    for m in sorted(set(re.findall(r'(?:openat\(AT_FDCWD, |execve\()"([^"]+)".*? = (?!-)', text))):
        say("      ", m)


def title_buttons(place, name):
    """The title bar asks the desktop which buttons it has (sctk-adwaita, by `dbus-send`):
    the first picture doesn't wait for that, and then they are where the desktop wants them."""
    ask = ["dbus-send", "--reply-timeout=100", "--print-reply=literal", "--dest=org.freedesktop.portal.Desktop",
           "/org/freedesktop/portal/desktop", "org.freedesktop.portal.Settings.Read", "string:a", "string:b"]
    for what, before in (("without a bus", []), ("on a bus of its own", ["dbus-run-session", "--"])):
        took = subprocess.run([*before, sys.executable, "-c", "import subprocess, sys, time\nfor _ in range(5):\n t = time.time()\n "
                               "subprocess.run(sys.argv[1:], capture_output=True)\n print((time.time() - t) * 1e3)", *ask],
                              env=place.env, capture_output=True, text=True, timeout=60).stdout.split()
        note(f"{name}: dbus-send {what} takes {ms([float(t) for t in took])}")
    slow = tempfile.mkdtemp(dir=TMP)
    with open(slow + "/dbus-send", "w") as f:
        f.write("#!/bin/sh\n/bin/sleep 0.3\necho '   variant       variant          close,minimize:'\n")
    os.chmod(slow + "/dbus-send", 0o755)
    first_picture(place, name + ", an answer that takes 300 ms", 6, PATH=slow)
    place.move(3, 990)
    with Viewer(place, picture("1.jpg"), PATH=slow) as v:
        v.shows("1.jpg")
        x, y = same(v, place, name, (3, 990))
        time.sleep(0.8)                                             # (and nothing else happens)
        shot = place.shot()
        keep(shot, name + "-on-the-left")
        ends = [len(shot.crop((x + a, y - 30, x + a + 90, y - 5)).getcolors(9999)) for a in (5, SIZE[0] - 95)]
        must(ends[0] > 8 > ends[1], f"the buttons aren't on the left: {ends} colours at the two ends")
        v.close()


def keys_after_a_title(place, name):
    """Whose are the keys once the title bar was clicked? GNOME gives them to the
    window; weston names the bar's own surface, which winit knows nothing of."""
    with Viewer(place, picture("1.jpg"), WAYLAND_DEBUG="1") as v:
        v.shows("1.jpg")
        x0, y0 = place.at(v, v.dump(), place.shot())
        place.move(x0 + 200, y0 + 200)
        place.click(x0 + 200, y0 - 15)
        time.sleep(0.5)
        place.keys("F11")
        time.sleep(1)
        heard = v.state()["full_screen"]
        lines = [line for line in v.words().splitlines() if "wl_keyboard" in line and "enter(" in line or "get_subsurface(" in line]
        say("     ", *lines[-12:], sep="\n      ")
        note(f"{name}: after a click on its title bar F11 is {'heard' if heard else 'not heard'}")
        v.kill()


def without_a_manager(name):
    """An X server and nothing else: no title bars, nobody who makes it full screen."""
    with X(manager=False) as place:
        with Viewer(place, picture("1.jpg")) as v:
            v.shows("1.jpg")
            same(v, place, name + "-1")
            v.ask("resize", w=640, h=480)
            v.until("the new size", lambda s: s["client"] == [640, 480])
            same(v, place, name + "-2-smaller")
            must(tuple(into_full(v, place, name)) == place.size, "it isn't as large as the screen")
            must(same(v, place, name + "-3-full") == (0, 0), "full screen isn't at the corner")
            out_of_full(v, (640, 480))
            must(v.state()["client"] == [640, 480], "it isn't as large as it was")
            same(v, place, name + "-4-back")
            place.press_close(v)
            v.ended()
        first_picture(place, name, 6)


def big_screen(name):
    """weston with a screen of 200%."""
    with Weston(scale=2) as place:
        with Viewer(place, picture("1.jpg"), size=(1400, 900)) as v:
            s = v.shows("1.jpg")
            must(s["dpi"] == 192, f"its DPI is {s['dpi']}")
            say("    client", s["client"], "first by", s["first_by"], s["first_miss"])
            same(v, place, name)
            note(f"{name}: 200%: {s['client']} pixels, the first frame by the {s['first_by']} ({s['first_miss']})")
            v.close()


def upright(name, make):
    """A screen that stands upright: its mode still says that it lies."""
    with make() as place, Viewer(place, picture("2.jpg"), size=None) as v:
        s = v.shows("2.jpg")
        want = [int(k * 0.85) for k in place.size]
        note(f"{name}: a first window of {s['client'][0]} x {s['client'][1]} on a screen of {place.size[0]} x {place.size[1]}, the first frame by the {s['first_by']}")
        must(near(s["client"], want), f"its window is {s['client']}, not {want}")
        if not place.wayland:
            same(v, place, name + "-1")
        must(tuple(into_full(v, place, name)) == place.size, "it isn't as large as the screen")
        if not place.wayland:
            must(same(v, place, name + "-2-full") == (0, 0), "full screen isn't at the corner")
        out_of_full(v, want)
        if place.wayland:
            in_and_out(v, want, name)
        v.close()


def in_and_out(v, want, name):
    """A picture, and F11 twice, the second a moment after the first, before the desktop has
    said a word or just after it: it ends as the window it was. (After a picture the
    next one has to wait for the desktop, and so has the answer to its word: weston
    left the window in full screen once, 2026-12-25. `window::full_late` asks again.)"""
    took = []
    for i in range(40):
        v.key("1" if i % 2 else "f")
        v.key("F11")
        time.sleep(i * 0.001)
        v.key("F11")
        since, right = time.time(), [None]

        def rests():
            ok = not v.pictures()[2] and near((s := v.state())["client"], want) and not s["full_screen"]
            right[0] = (right[0] or time.time()) if ok else None
            return ok and time.time() - right[0] > 0.7
        wait(f"the window again, {i} ms between F11 and F11", rests, 6)
        took.append((right[0] - since) * 1e3)
    late = [f"{t:.0f}" for t in took if t > 450]
    note(f"{name}: 40 times F11 twice: a window again after {sorted(took)[20]:.0f} ms (median); asked again {len(late)} times: {' '.join(late)}")


def scales_between(name):
    """125, 150 and 175%: a Wayland desktop says 200% of such a screen, and the truth only
    to a window. It has 85% of the screen at each, and comes back as large as it was left."""
    mode = (2560, 1440)
    for scale, turned in ((1.25, False), (1.5, False), (1.75, False), (1.5, True), (2, False)):
        what = f"{name}: {scale:.0%}" + (", upright" if turned else "")
        with Sway(mode, scale, turned) as place:
            left = [k * 9 // 10 for k in place.size]
            with Viewer(place, picture("1.jpg"), size=None) as v:
                s = v.shows("1.jpg")
                want = [int(k * 0.85) for k in place.size]
                note(f"{what}: a first window of {s['client'][0]} x {s['client'][1]}, the first frame by the {s['first_by']} ({s['first_miss']}), {v.pictures()[0]} pictures")
                must(s["dpi"] == round(96 * scale), f"{what}: its DPI is {s['dpi']}")
                must(near(s["client"], want), f"{what}: its window is {s['client']}, not {want}")
                keep(place.shot(), f"{name}-{scale}{'-upright' if turned else ''}")
                size = into_full(v, place, what)
                if tuple(size) == place.size:
                    same(v, place, f"{name}-{scale}-full")
                out_of_full(v, want)
                v.ask("resize", w=left[0], h=left[1])
                left = v.until("its new size", lambda s: near(s["client"], left))["client"]
                v.close()
            for _ in range(2):
                with Viewer(place, picture("1.jpg"), size=None) as v:
                    s = v.shows("1.jpg")
                    must(near(s["client"], left, 1), f"{what}: it was left at {left} and comes back {s['client']}, at {s['dpi']} DPI, its first frame by the {s['first_by']} ({s['first_miss']})")
                    v.close()


def on_a_mac():
    """It opens, shows the picture and closes. (The rest: window_mac.py.)"""
    place = Mac()
    trace = TMP + "/trace"
    for i in range(6):
        with Viewer(place, picture("1.jpg"), trace=trace + str(i)) as v:
            s = v.shows("1.jpg", 40)
            must(s["first_paint_done"], "it has shown nothing")
            time.sleep(0.5)
            if i == 0:
                say("    ", {k: s[k] for k in ("client", "dpi", "first_by", "first_miss", "full_screen")})
                subprocess.run(["screencapture", "-x", os.path.join(A.out, "mac-1-open.png")], timeout=30)
                v.key("PageDown")
                v.shows("2.jpg")
                v.ask("resize", w=1200, h=820)
                time.sleep(0.5)
                say("    after a resize:", v.state()["client"])
                subprocess.run(["screencapture", "-x", os.path.join(A.out, "mac-2-paged.png")], timeout=30)

                def cpu():
                    t = subprocess.run(["ps", "-o", "cputime=", "-p", str(v.pid)], capture_output=True, text=True).stdout.strip()
                    return sum(float(p) * 60 ** k for k, p in enumerate(reversed(t.split(":")))) * 1e3
                # (On a slow Mac it is busy with the next pictures for some seconds.)
                since = time.time()
                before = None
                while before != (before := cpu()) and time.time() < since + 40:
                    time.sleep(2)
                busy = time.time() - since
                time.sleep(10)
                used = cpu() - before
                note(f"at rest, after {busy:.0f} s: {used:.0f} ms of CPU in 10 s (counted in steps of 10)")
                if used > 20:
                    subprocess.run(["sample", str(v.pid), "5", "-file", os.path.join(A.out, "mac-not-at-rest.txt")], timeout=60)
                    raise Fault("it isn't at rest")
            v.close()
        steps, _ = steps_of(trace + str(i))
        note(f"start {i + 1}: " + ", ".join(f"{k} {(t - v.started) * 1e3:.0f}" for k, t in sorted(steps.items(), key=lambda s: s[1]) if t) + " ms")


# ---------------------------------------------------------------- all of it

def tests():
    """(name, what it does), one after the other."""
    held = {}

    def one(name, make):
        if name not in held:
            held[name] = make()
        return held[name]

    def x():
        return one("x", X)

    def w():
        return one("weston", Weston)

    def seen():
        name = "weston on X11"
        if name in held and held[name].weston.poll() is not None:
            held.pop(name).end()
        return one(name, lambda: Weston(seen=True))

    def of(what, test):
        """A test in weston on X11; should that go down: what it was told last."""
        place = seen()
        try:
            test(place, what)
        except Exception as e:
            why = place.fell()
            if not why:
                raise
            with open(os.path.join(A.out, what + "-wayland.log"), "wb") as log:
                p = subprocess.Popen([A.program, picture("1.jpg")], env={**seen().env, "WAYLAND_DEBUG": "1"}, stdout=log, stderr=log)
                time.sleep(4)
                p.kill()
                p.wait()
            raise Fault(f"{e}; {why}") from None
    n = 15
    no_bus = {"PATH": "/nonexistent"}
    yield "x11-early", lambda: with_its_desktop("x11-early")
    yield "x11-start", lambda: (first_picture(x(), "X11", n), first_picture(x(), "X11, no input method, plain C", n, XMODIFIERS="@im=none", LANG="C", LC_ALL="C"),
                                first_picture(x(), "X11, one core", 6, before=["taskset", "-c", "1"]))
    yield "wayland-start", lambda: (first_picture(w(), "Wayland", n), first_picture(w(), "Wayland, no dbus-send to ask", n, **no_bus),
                                    first_picture(w(), "Wayland, one core", 6, before=["taskset", "-c", "1"]))
    yield "x11-journey", lambda: journey(x(), "x11-journey")
    yield "x11-grown", lambda: grown(x(), "x11-grown")
    yield "x11-unseen", lambda: out_of_sight(x(), "x11-unseen")
    yield "x11-place", lambda: place_kept(x(), "x11-place")
    yield "x11-place-strace", lambda: looked_into(x(), "x11-place-strace", size=None)
    yield "x11-null", lambda: null_window(x(), "x11-null")
    yield "x11-second", lambda: second_window(x(), "x11-second")
    yield "x11-scales", lambda: scales(x(), "x11-scales")
    yield "x11-poor", lambda: poor(x(), "x11-poor")
    yield "x11-words", lambda: late_words(x(), "x11-words")
    yield "x11-libraries", lambda: libraries(x(), "x11-libraries")
    yield "x11-strace", lambda: looked_into(x(), "x11-strace")
    yield "x11-bare", lambda: without_a_manager("x11-bare")
    yield "x11-upright", lambda: upright("x11-upright", lambda: X(turned=True))
    yield "x11-closed", lambda: closed_in_a_load(x(), "x11-closed")
    yield "x11-rest", lambda: at_rest(x(), "x11-rest")
    yield "wayland-journey", lambda: of("wayland-journey", journey)
    yield "wayland-grown", lambda: of("wayland-grown", grown)
    yield "wayland-unseen", lambda: of("wayland-unseen", out_of_sight)
    yield "wayland-second", lambda: of("wayland-second", second_window)
    yield "wayland-buttons", lambda: of("wayland-buttons", title_buttons)
    yield "wayland-keys", lambda: of("wayland-keys", keys_after_a_title)
    yield "wayland-poor", lambda: of("wayland-poor", poor)
    yield "wayland-libraries", lambda: libraries(w(), "wayland-libraries")
    yield "wayland-strace", lambda: looked_into(w(), "wayland-strace")
    yield "wayland-200", lambda: big_screen("wayland-200")
    yield "wayland-upright", lambda: upright("wayland-upright", lambda: Weston(turned=True))
    yield "wayland-between", lambda: scales_between("wayland-between")
    yield "wayland-closed", lambda: closed_in_a_load(w(), "wayland-closed")
    yield "wayland-rest", lambda: at_rest(w(), "wayland-rest")
    yield "x11-lost", lambda: lost("x11-lost", X, "dfv_app: the screen went away (the X server has gone)")
    yield "wayland-lost", lambda: lost("wayland-lost", Weston)
    yield "x11-starts", lambda: starts(x(), "x11-starts")
    yield "x11-sequences", lambda: sequences(x(), "x11-sequences")
    yield "wayland-sequences", lambda: sequences(w(), "wayland-sequences")
    yield "", lambda: [p.end() for p in held.values()]


def drag_source(x, y, *files):
    """A magenta window that `files` are dragged from, as from a file manager."""
    import gi
    gi.require_version("Gtk", "3.0")
    from gi.repository import Gdk, Gtk
    w = Gtk.Window(title="files")
    w.set_default_size(160, 160)
    box = Gtk.EventBox()
    css = Gtk.CssProvider()
    css.load_from_data(b"* { background: #ff00ff; }")
    box.get_style_context().add_provider(css, 800)
    w.add(box)
    box.drag_source_set(Gdk.ModifierType.BUTTON1_MASK, [], Gdk.DragAction.COPY | Gdk.DragAction.MOVE)
    box.drag_source_add_uri_targets()
    box.connect("drag-data-get", lambda _w, _c, data, *_: data.set_uris(["file://" + f for f in files]))
    w.connect("destroy", Gtk.main_quit)
    w.move(int(x), int(y))
    w.show_all()
    signal.signal(signal.SIGTERM, signal.SIG_DFL)
    Gtk.main()


def main():
    global TMP, PICTURES
    if sys.argv[1:2] == ["drag"]:
        return drag_source(*sys.argv[2:])
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("program", type=os.path.abspath)
    p.add_argument("--tests", type=os.path.abspath)
    p.add_argument("--out", type=os.path.abspath, default="window")
    p.add_argument("--only", nargs="*", default=[])
    p.add_argument("--sequences", type=int, default=200)
    p.add_argument("--seed", type=int, default=1)
    p.parse_args(namespace=A)
    os.makedirs(A.out, exist_ok=True)
    TMP = tempfile.mkdtemp(prefix="dfv", dir="/tmp")
    PICTURES = TMP + "/pictures"
    began = time.time()
    try:
        make_pictures()
        say(f"pictures made in {time.time() - began:.0f} s")
        for name, test in window_mac.tests(sys.modules[__name__]) if MAC else tests():
            if name and A.only and not any(name.startswith(o) for o in A.only):
                continue
            since = time.time()
            say(f"== {name}") if name else None
            faulthandler.dump_traceback_later(900 if MAC else 420, exit=True)
            try:
                test()
            except Exception as e:
                faults.append(f"{name}: {e}")
                say(f"   FAULT {e}")
                if not isinstance(e, Fault):
                    traceback.print_exc()
            say(f"   ({time.time() - since:.0f} s)") if name else None
    finally:
        for folder in glob.glob(TMP + "/*"):
            os.chmod(folder, 0o700) if os.path.isdir(folder) else None
        shutil.rmtree(TMP, ignore_errors=True)
    say("\nMEASURED", *notes, sep="\n  ")
    left = [note for note in notes if re.search("left out", note, re.I)]
    if left:
        say("\nNOT SHOWN, as this machine can't:", *left, sep="\n  ")
        print(f"::notice::the window: {len(left)} parts not shown here, as this machine can't: " + "; ".join(n.split(":")[0].strip() for n in left))
    say(f"\n{len(faults)} FAULTS" if faults else "\nALL WELL", *faults, sep="\n  ")
    return 1 if faults else 0


if __name__ == "__main__":
    threading.stack_size(1 << 20)
    sys.exit(main())
