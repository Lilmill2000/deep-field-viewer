"""Writes `crop.txt`, which the tests of `crop.rs` compare with: what 1.1.0's window
does with keys, clicks and the wheel while its crop tool is open, and the pixels of a
TIFF file that it saves of a box turned by 3.4 degrees.

    .venv\\Scripts\\python.exe native\\dfv_app\\src\\viewer\\tools\\tables\\make_crop.py

Nothing appears on the screen: the program's window is made on Qt's "offscreen"
platform. It gets settings of its own, not the user's. The same table comes out each
time. (With a number and a file behind the command: other random steps, written there,
for the tests with DFV_STEPS=that file.)

The lines, in columns parted by tabs:

    file    width, height, PPI, and the CRC-32 of the pixels (RGB) of the saved TIFF
    look    a step (below) and the window after it; "~" is what the line before has there

The steps:
    size W H            the canvas gets that size (with the tool open)
    key K [MODS]        MODS: shift, ctrl
    button NAME         one of the toolbar
    hover P             P: a place of the box (mid, nw, n, ne, e, se, s, sw, w, turn), or
                        beside: 20 px from the canvas's lower left corner
    press P [right], to DX DY [MODS], up        a drag, from there
    double P
    wheel P N [MODS]
    panel NAME          a click on one of the panel's controls
    focus NAME          one of them gets the keyboard (a list isn't opened)
    type TEXT, enter    in the panel's field that was clicked, with its text selected
    hold NAME           Export, to a file of that name: it is being saved from then on
    cancelled           that save has been given up and has ended
    close               the window's close button during it, answered with "Keep"

The columns after it:
    the tool is open, full screen, fitted, a save runs: 1 or 0 each
    the canvas's size
    the box: middle, width, height, angle; nothing: there is none
    zoom and the middle of the view, unless it is fitted
    the picture
    the line at the bottom ("Loaded ..." without the rest)
    what was asked for: the titles of the system's dialogs
    the pointer's shape, after `hover`
"""
import math
import os
import random
import shutil
import sys
import tempfile
import threading
import time
import types
import zlib

# Before anything of the program: no screen, and no folder of the user's.
SCRATCH = tempfile.mkdtemp(prefix="dfv-tables-")
os.environ["QT_QPA_PLATFORM"] = "offscreen"
os.environ["LOCALAPPDATA"] = tempfile.tempdir = SCRATCH

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, *[os.pardir] * 6))
sys.path.insert(0, ROOT)

import numpy as np                                  # noqa: E402
from PIL import Image                               # noqa: E402
from PySide6 import QtCore, QtGui, QtWidgets        # noqa: E402
from PySide6.QtTest import QTest                    # noqa: E402

import deep_field_viewer as dfv     # noqa: E402
import imaging as im                # noqa: E402

Qt = QtCore.Qt
LEFT, RIGHT, NONE = Qt.MouseButton.LeftButton, Qt.MouseButton.RightButton, Qt.KeyboardModifier.NoModifier
CURSORS = {Qt.CursorShape.ArrowCursor: "arrow", Qt.CursorShape.PointingHandCursor: "hand",
           Qt.CursorShape.ClosedHandCursor: "grab", Qt.CursorShape.SizeAllCursor: "move",
           Qt.CursorShape.SizeFDiagCursor: "nwse", Qt.CursorShape.SizeBDiagCursor: "nesw",
           Qt.CursorShape.SizeVerCursor: "vertical", Qt.CursorShape.SizeHorCursor: "horizontal",
           Qt.CursorShape.CrossCursor: "cross"}
KEYS = {"Left": Qt.Key.Key_Left, "Right": Qt.Key.Key_Right, "Up": Qt.Key.Key_Up, "Down": Qt.Key.Key_Down,
        "Esc": Qt.Key.Key_Escape, "Enter": Qt.Key.Key_Return, "Space": Qt.Key.Key_Space, "Home": Qt.Key.Key_Home,
        "End": Qt.Key.Key_End, "PageDown": Qt.Key.Key_PageDown, "PageUp": Qt.Key.Key_PageUp, "F11": Qt.Key.Key_F11,
        "Backspace": Qt.Key.Key_Backspace, "Delete": Qt.Key.Key_Delete}
PLACES = {"mid": (0, 0), "nw": (-1, -1), "n": (0, -1), "ne": (1, -1), "e": (1, 0), "se": (1, 1), "s": (0, 1),
          "sw": (-1, 1), "w": (-1, 0)}


class Settings(QtCore.QSettings):
    """In place of the user's own, which are in the registry."""

    def __init__(self, *_):
        super().__init__(os.path.join(SCRATCH, "settings.ini"), QtCore.QSettings.Format.IniFormat)


QtCore.QSettings = Settings


class Later(threading.Thread):
    """A save does its work when the script says so."""
    held = None

    def start(self):
        if self.name == "save" and Later.held is not None:
            Later.held.append(self)
        else:
            super().start()


def photo(w, h):
    """`photo` in save/tests.rs."""
    y, x = np.mgrid[0:h, 0:w].astype(np.uint32)
    odd = (y * np.uint32(40_503))
    odd = (odd << np.uint32(11)) | (odd >> np.uint32(21))
    grain = ((x * np.uint32(2_654_435_761)) ^ odd) >> np.uint32(29)
    ring = (x * x + y * y) // 4096
    return np.stack([(x // 5 + grain) & 255, (y // 4 + ring % 40) & 255,
                     ((((x ^ y) // 3) & 255) // 2 + (grain & 255)) & 255], -1).astype(np.uint8)


def num(x):
    """All the digits of a number."""
    return repr(int(x)) if x == int(x) else repr(float(x))


class Window:
    def __init__(self, folder):
        self.asked, self.path, self.at = [], "", None
        self.app = QtWidgets.QApplication([])
        QtWidgets.QMessageBox.critical = staticmethod(lambda parent, title, text: self.asked.append(text))
        QtWidgets.QFileDialog.getOpenFileName = staticmethod(lambda *a: (self.asked.append(a[1]), ("", ""))[1])
        QtWidgets.QFileDialog.getSaveFileName = staticmethod(lambda *a: (self.asked.append(a[1]), (self.path, ""))[1])
        dfv.windows_relaunch_info = lambda *_: None
        dfv.threading = types.SimpleNamespace(**{**vars(threading), "Thread": Later})
        dfv.Main.ask_close_during_save = lambda this: (self.asked.append("close"), None)[1]
        self.win = win = dfv.Main()
        assert win.settings.fileName().endswith("settings.ini")
        win.resize(1300, 800)
        win.show()
        win.activateWindow()
        self.canvas = win.canvas
        self.after()
        win.open_path(os.path.join(folder, "1.tif"))
        self.settle()
        assert win.isActiveWindow() and win.store.width == 3000
        win._panel()
        self.controls = dict(crop=win.crop_group, screen=win.rb_screen, print=win.rb_print, free=win.rb_free,
                             thirds=win.thirds_check, safe=win.safe_check, angle=win.angle_spin, format=win.fmt_box,
                             across=win.sw_edit, quality=win.q_spin, colour=win.colour_box,
                             largest=self.button("Largest"), centre=self.button("Center"), level=self.button("Level"))
        self.canvas.setFocus()

    def button(self, text):
        return next(w for w in self.win.dock.findChildren(QtWidgets.QPushButton) if w.text() == text)

    def after(self):
        for _ in range(3):
            self.app.processEvents()

    def settle(self):
        """Nothing is being opened or loaded, and all is drawn."""
        end = time.monotonic() + 30
        while (self.win.pending_path or self.win.loading) and time.monotonic() < end:
            self.app.processEvents()
            time.sleep(0.001)
        assert not self.win.pending_path and not self.win.loading
        self.win.tick()
        self.after()

    def place(self, p, must=True):
        """Where P is in the canvas: whole pixels, as a mouse has them."""
        c = self.canvas
        if p == "beside":
            return 20, c.height() - 21
        x, y = c.handle if p == "turn" else c.to_widget(*c.box.point(*PLACES[p]))
        if must:
            assert 0 <= x < c.width() and 0 <= y < c.height(), p
        return math.floor(x), math.floor(y)

    def mouse(self, kind, at, button, mods=NONE):
        """As from the system, by way of the window's own event."""
        down = Qt.MouseButton.NoButton if kind == QtCore.QEvent.Type.MouseButtonRelease else button
        which = Qt.MouseButton.NoButton if kind == QtCore.QEvent.Type.MouseMove else button
        at = QtCore.QPointF(*at)
        self.app.sendEvent(self.canvas, QtGui.QMouseEvent(kind, at, self.canvas.mapToGlobal(at), which, down, mods))
        self.after()

    def do(self, step):
        win, canvas, Type = self.win, self.canvas, QtCore.QEvent.Type
        what, *of = step.split(" ")
        mods = NONE
        if of and of[-1] in ("shift", "ctrl"):
            mods = getattr(Qt.KeyboardModifier, of.pop().capitalize() + "Modifier" if of[-1] == "shift" else "ControlModifier")
        if what == "size":
            w, h = map(int, of)
            win.resize(win.width() + w - canvas.width(), win.height() + h - canvas.height())
            self.after()
            assert (canvas.width(), canvas.height()) == (w, h), (canvas.width(), canvas.height())
        elif what == "key":
            to = self.app.focusWidget() or win
            QTest.keyClick(to, KEYS[of[0]] if of[0] in KEYS else of[0], mods)
        elif what == "button":
            acts = {a.text(): a for a in win.toolbar.actions()}
            act = acts[{"open": "Open\u2026", "save": "Save as\u2026", "before": "\u25c0", "next": "\u25b6", "fit": "Fit",
                        "one": "100%", "less": "\u2212", "more": "+", "crop": "Crop / export", "full": "Full screen"}[of[0]]]
            QTest.mouseClick(win.toolbar.widgetForAction(act), LEFT)
        elif what == "hover":
            self.mouse(Type.MouseMove, self.place(of[0]), Qt.MouseButton.NoButton)
        elif what == "press":
            self.at = self.place(of[0])
            self.held = RIGHT if of[1:] == ["right"] else LEFT
            self.mouse(Type.MouseMove, self.at, Qt.MouseButton.NoButton)
            self.mouse(Type.MouseButtonPress, self.at, self.held)
        elif what == "to":
            self.to = self.at[0] + int(of[0]), self.at[1] + int(of[1])
            self.mouse(Type.MouseMove, self.to, self.held, mods)
        elif what == "up":
            self.mouse(Type.MouseButtonRelease, self.to, self.held)
        elif what == "double":
            at = self.place(of[0])
            for kind in (Type.MouseButtonPress, Type.MouseButtonRelease, Type.MouseButtonDblClick, Type.MouseButtonRelease):
                self.mouse(kind, at, LEFT)
        elif what == "wheel":
            at, n = QtCore.QPointF(*self.place(of[0])), int(of[1])
            for _ in range(abs(n)):     # (more than a notch at once is one step of the box to 1.1.0)
                self.app.sendEvent(canvas, QtGui.QWheelEvent(
                    at, at, QtCore.QPoint(), QtCore.QPoint(0, 120 if n > 0 else -120), Qt.MouseButton.NoButton, mods,
                    Qt.ScrollPhase.NoScrollPhase, False))
        elif what == "panel":
            w = self.controls[of[0]]
            at = QtCore.QPoint(12, 9) if w is win.crop_group else QtCore.QPoint(8, w.height() // 2)
            QTest.mouseClick(w, LEFT, NONE, at)
            if of[0] == "angle":
                QTest.keyClick(self.app.focusWidget(), Qt.Key.Key_A, Qt.KeyboardModifier.ControlModifier)
        elif what == "focus":
            self.controls[of[0]].setFocus()
        elif what == "type":
            for c in of[0]:
                QTest.keyClick(self.app.focusWidget(), c)
        elif what == "enter":
            QTest.keyClick(self.app.focusWidget(), Qt.Key.Key_Return)
        elif what == "hold":
            Later.held, self.path = [], os.path.join(SCRATCH, "out", of[0])
            win.start_export()
            self.path = ""
            assert win.busy and len(Later.held) == 1
        elif what == "cancelled":
            assert win.cancel.is_set()
            thread, Later.held = Later.held[0], None
            thread.start()
            thread.join()
            win.tick()
            assert not win.busy
        elif what == "close":
            win.close()
        else:
            raise ValueError(step)
        self.after()
        if not win.busy:
            self.settle()

    def state(self, step):
        win, c = self.win, self.canvas
        b = c.box
        line = win.msg.text()
        asked, self.asked = "|".join(self.asked), []
        return ["".join(str(int(v)) for v in (win.crop_on(), win.isFullScreen(), c.fitted, win.busy)),
                f"{c.width()} {c.height()}",
                " ".join(map(num, (b.cx, b.cy, b.w, b.h, b.angle))) if b else "",
                "" if c.fitted else " ".join(map(num, (c.zoom, c.cx, c.cy))),
                os.path.basename(win.store.path), "Loaded ..." if line.startswith("Loaded ") else line, asked,
                CURSORS[c.cursor().shape()] if step.startswith("hover") else ""]


# Each key and each click once, with the box there, then without one, closed, in full
# screen and during a save. (At 1:1 a pixel is one of the picture's, whatever the canvas.)
STEPS = """
size 900 700
key C
size 900 700
key ]
key Left
wheel beside 1 ctrl
panel crop
hover beside
key ]
hover mid
double mid
key ]
key [
key } shift
key { shift
key 1
key Left
key Right shift
key Up
key Down shift
key Home
key End
key Enter
key Space
key Backspace
key Delete
key r
key x
key +
key =
key -
key 1
key f
key 0
key 1
hover mid
hover beside
wheel mid 1
wheel mid -1
wheel mid 1 shift
wheel mid 1 shift
wheel mid -1 shift
wheel mid 2 shift
wheel beside 1 shift
wheel mid 1 ctrl
wheel mid -2 ctrl
wheel beside 1 ctrl
panel level
key f
wheel mid 6 shift
hover nw
hover se
hover ne
hover sw
hover e
hover turn
hover mid
press mid
to 30 -20
to 5000 5000
to 40 12
up
press se
to 25 9
to -5000 -5000
to 10 10
up
press turn
to 60 5
to 60 5 shift
to -200 90
up
hover nw
press beside
to 30 -20
up
key f
press mid right
to 25 25
up
key f
double beside
double beside
press mid
to 10 10
key C
to 20 20
up
key C
wheel mid 5 shift
press nw
to 10 10
key Esc
to 20 20
up
button crop
wheel mid 4 shift
panel free
hover n
hover e
hover s
hover w
press e
to -60 40
up
press n
to 12 35
up
press sw
to 31 -33
up
key 1
key Left
panel largest
panel centre
panel screen
panel thirds
panel print
panel safe
panel screen
panel angle
type 3.4
key 1
enter
key ]
hover beside
double beside
double beside
key ]
panel level
press beside
to 0 0
up
size 700 640
size 1100 740
key F11
key f
key ]
key Left
key Esc
key C
key F11
key C
wheel mid 3 shift
key PageDown
key F11
key PageUp
button next
wheel mid 3 shift
button before
wheel mid 3 shift
key o ctrl
key s ctrl
button save
button open
button fit
button one
button more
button less
button full
key F11
key f
focus format
key 1
key +
key f
key PageDown
key PageUp
key C
key C
focus colour
key 1
key 0
key c
key c
focus angle
key f
key c
key PageDown
key PageUp
key 1
key F11
key F11
key Esc
key C
focus across
key f
key PageDown
key PageUp
key s ctrl
panel thirds
key 1
key f
key -
key 0
key PageDown
key PageUp
key ]
key C
key C
panel thirds
key ]
hold x.tif
key C
key C
wheel mid 3 shift
key ]
key Left
hover mid
press mid
to 30 30
up
key f
double mid
key PageDown
button next
key s ctrl
key o ctrl
close
key F11
key Esc
key Esc
key Esc
cancelled
key ]
hover mid
key Esc
key Esc
key s ctrl
button crop
panel crop
key C
button crop
panel crop
key Esc
""".split("\n")[1:-1]


def at_random(rng):
    """Gives a function that has the next steps, for the window as it is."""
    turns = ["[", "]", "{ shift", "} shift"]
    boxes = ["mid", "nw", "ne", "se", "sw", "turn"]

    def one(window):
        c = window.canvas
        inside = lambda p: all(12 < x < size - 12 for x, size in zip(window.place(p, False), (c.width(), c.height())))
        if not window.win.crop_on():
            return ["key C"]
        if not c.box:
            return ["panel crop"]
        roll = rng.random()
        there = [p for p in boxes if inside(p)]
        if roll < 0.35 and there:
            p, steps = rng.choice(there), []
            steps.append(f"press {p}")
            for _ in range(rng.randrange(1, 4)):
                steps.append(f"to {rng.randrange(-300, 300)} {rng.randrange(-250, 250)}" + rng.choice(["", " shift"]))
            return steps + ["up"]
        if roll < 0.5:
            return [f"wheel beside {rng.choice([-3, -2, -1, 1, 2, 3])} {rng.choice(['shift', 'ctrl'])}"]
        if roll < 0.65:
            return [f"key {rng.choice(turns)}"]
        if roll < 0.75:
            return ["key " + rng.choice(["Left", "Right", "Up", "Down"]) + rng.choice(["", " shift"])] if not c.fitted else ["key 1"]
        if roll < 0.85:
            return [rng.choice(["key f", "key 1", "key +", "key -", "wheel beside 1", "wheel beside -2", "double beside"])]
        if roll < 0.9 and there:
            return ["hover " + rng.choice(there)]
        if roll < 0.95:
            return ["key " + rng.choice(["C", "PageDown", "PageUp", "F11", "Esc"])]
        return ["panel " + rng.choice(["level", "largest", "centre", "free", "screen", "print", "thirds"]), "double beside", "key f"]

    return one


def main():
    folder = os.path.join(SCRATCH, "pictures")
    os.makedirs(folder), os.makedirs(os.path.join(SCRATCH, "out"))
    for name, w, h in (("1.tif", 3000, 2000), ("2.tif", 1200, 1500), ("3.tif", 2400, 700)):
        Image.fromarray(photo(w, h)).save(os.path.join(folder, name))
    seed, to = (int(sys.argv[1]), sys.argv[2]) if len(sys.argv) > 2 else (12, os.path.join(HERE, "crop.txt"))
    window, lines, last = Window(folder), [], [None] * 8

    def look(step):
        nonlocal last
        window.do(step)
        now = window.state(step)
        lines.append("\t".join(["look", step] + ["~" if a == b else a for a, b in zip(now, last)]))
        last = now

    # The TIFF: the largest box of 1920 x 1080, turned.
    win = window.win
    for step in ("key C", "size 900 700", "panel crop", "panel angle", "type 3.4", "enter"):
        window.do(step)
    win.fmt_box.setCurrentIndex(win.fmt_box.findData("tiff"))
    window.path = os.path.join(SCRATCH, "out", "turned.tif")
    win.start_export()
    window.path = ""
    while win.busy:
        window.after()
        win.tick()
    with Image.open(os.path.join(SCRATCH, "out", "turned.tif")) as saved:
        assert saved.mode == "RGB"
        ppi = saved.info.get("dpi", (0, 0))[0]
        lines.append(f"file\t{saved.width}\t{saved.height}\t{num(round(float(ppi)))}\t{zlib.crc32(saved.tobytes())}")
    for step in ("panel level", "panel crop", "button crop"):
        window.do(step)
    canvas = window.canvas
    canvas.setFocus()
    canvas.fit_view()
    window.asked = []

    for step in STEPS if len(sys.argv) < 3 else STEPS[:2]:
        look(step)
    one = at_random(random.Random(seed))
    for step in ("key F11",) if win.isFullScreen() else ():
        look(step)
    count = 700 if len(sys.argv) < 3 else 4000
    while len(lines) < count:
        for step in one(window):
            look(step)
    assert not os.listdir(os.path.join(SCRATCH, "out"))[1:]
    with open(to, "w", encoding="utf-8", newline="\n") as f:
        f.write("\n".join(lines) + "\n")
    print(len(lines), "lines")
    sys.stdout.flush()
    win.close()
    window.after()
    shutil.rmtree(SCRATCH, True)
    os._exit(0)     # (threads of the engine's may still be about)


main()
