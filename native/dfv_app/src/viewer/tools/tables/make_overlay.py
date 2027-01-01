"""Writes what the tests of `overlay.rs` compare with, from 1.1.0's own canvas:
`overlay.txt`, and its drawings of the crop box as `../overlay/qt_*.png`.

    .venv\\Scripts\\python.exe native\\dfv_app\\src\\viewer\\tools\\tables\\make_overlay.py

Nothing appears on the screen: the canvas is made on Qt's "offscreen" platform
and never shown; no settings are read. The same files come out each time.
"""
import math
import os
import random
import shutil
import sys
import tempfile
import types

# Before anything of the program: no screen, and no folder of the user's.
SCRATCH = tempfile.mkdtemp(prefix="dfv-tables-")
os.environ["QT_QPA_PLATFORM"] = "offscreen"
os.environ["LOCALAPPDATA"] = tempfile.tempdir = SCRATCH

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, *[os.pardir] * 6))
SHOTS = os.path.join(HERE, os.pardir, "overlay")
sys.path.insert(0, ROOT)

from PySide6 import QtCore, QtGui, QtWidgets     # noqa: E402

import deep_field_viewer as dfv     # noqa: E402
import imaging as im                # noqa: E402

dfv.im = im

Qt, Event = QtCore.Qt, QtCore.QEvent.Type
CURSORS = {Qt.CursorShape.ArrowCursor: "arrow", Qt.CursorShape.PointingHandCursor: "hand",
           Qt.CursorShape.ClosedHandCursor: "grab", Qt.CursorShape.SizeAllCursor: "move",
           Qt.CursorShape.SizeFDiagCursor: "nwse", Qt.CursorShape.SizeBDiagCursor: "nesw",
           Qt.CursorShape.SizeVerCursor: "vertical", Qt.CursorShape.SizeHorCursor: "horizontal",
           Qt.CursorShape.CrossCursor: "cross"}
KEYS = {"left": Qt.Key.Key_Left, "right": Qt.Key.Key_Right, "up": Qt.Key.Key_Up, "down": Qt.Key.Key_Down,
        "[": Qt.Key.Key_BracketLeft, "]": Qt.Key.Key_BracketRight, "{": Qt.Key.Key_BraceLeft,
        "}": Qt.Key.Key_BraceRight, "x": Qt.Key.Key_X}
PICTURES = [(6000, 4000), (300, 200), (1366, 768), (29_566, 14_321), (64, 64), (1, 1), (4000, 300)]
SHAPES = [1.5, 2 / 3, 16 / 9, 1.0, 12.0, 0.05]


class Math:
    """`math` with the last digit of its cosines and sines moved, as another
    system's may be."""

    def __init__(self, cos, sin):
        self.cos = lambda t: math.nextafter(math.cos(t), cos)
        self.sin = lambda t: math.nextafter(math.sin(t), sin)

    def __getattr__(self, name):
        return getattr(math, name)


OTHERS = [Math(cos, sin) for cos in (-math.inf, math.inf) for sin in (-math.inf, math.inf)]


def num(x):
    """All the digits of a number."""
    return repr(int(x)) if x == int(x) else repr(x)


class Canvas(dfv.Canvas):
    """1.1.0's canvas without a picture's pixels. `passed`: the last event went
    on to the view."""

    def __init__(self, dpr=1.0):
        super().__init__()
        self.dpr, self.passed = dpr, False

    def devicePixelRatioF(self):
        return self.dpr

    def set_zoom(self, *args):
        self.passed = True
        super().set_zoom(*args)

    def pan_by(self, *args):
        self.passed = True
        super().pan_by(*args)

    def fit_view(self):
        self.passed = True
        super().fit_view()

    def paint(self, image=None):
        """As the screen does after each change: that is when the turn handle
        gets its place."""
        image = image or QtGui.QImage(1, 1, QtGui.QImage.Format.Format_RGB32)
        p = QtGui.QPainter(image)
        if self.box:
            self._paint_box(p)
        else:
            self.handle = None
        p.end()
        return image

    def mouse(self, kind, x, y, button, shift=False):
        at = QtCore.QPointF(x, y)
        down = Qt.MouseButton.NoButton if button is None else Qt.MouseButton.LeftButton
        mods = Qt.KeyboardModifier.ShiftModifier if shift else Qt.KeyboardModifier.NoModifier
        which = down if kind != Event.MouseMove else Qt.MouseButton.NoButton
        event = QtGui.QMouseEvent(kind, at, at, which, down, mods)
        {Event.MouseButtonPress: self.mousePressEvent, Event.MouseMove: self.mouseMoveEvent,
         Event.MouseButtonRelease: self.mouseReleaseEvent,
         Event.MouseButtonDblClick: self.mouseDoubleClickEvent}[kind](event)

    def roll(self, x, y, delta, shift, ctrl):
        mods = Qt.KeyboardModifier.NoModifier
        if shift:
            mods |= Qt.KeyboardModifier.ShiftModifier
        if ctrl:
            mods |= Qt.KeyboardModifier.ControlModifier
        at = QtCore.QPointF(x, y)
        self.wheelEvent(QtGui.QWheelEvent(at, at, QtCore.QPoint(), QtCore.QPoint(0, delta), Qt.MouseButton.NoButton,
                                          mods, Qt.ScrollPhase.NoScrollPhase, False))

    def type(self, key, shift):
        mods = Qt.KeyboardModifier.ShiftModifier if shift else Qt.KeyboardModifier.NoModifier
        event = QtGui.QKeyEvent(Event.KeyPress, KEYS[key], mods)
        self.keyPressEvent(event)
        self.passed |= not event.isAccepted()

    def state(self):
        b = self.box
        return (b.cx, b.cy, b.w, b.h, b.angle) if b else (0.0,) * 5

    def keep(self):
        """What an event can change, to be put back."""
        return (dict(self.box.__dict__) if self.box else None, self.drag, self.cursor(),
                (self.zoom, self.cx, self.cy, self.fitted))

    def restore(self, kept):
        box, self.drag, cursor, (self.zoom, self.cx, self.cy, self.fitted) = kept
        if box:
            self.box.__dict__.update(box)
        self.setCursor(cursor)

    def decided_by_rounding(self, act):
        """Whether act() gives another box with the last digits of another system,
        or in a picture a hair larger or smaller all round."""
        if not self.box:
            return False
        kept, ends = self.keep(), []
        hair = (self.box.sw + self.box.sh) * 1e-15
        for im.math, more in [(math, 0), *((other, 0) for other in OTHERS), (math, hair), (math, -hair)]:
            b = self.box
            b.sw, b.sh, b.cx, b.cy = b.sw + 2 * more, b.sh + 2 * more, b.cx + more, b.cy + more
            self.cx, self.cy = self.cx + more, self.cy + more
            if self.drag and self.drag[0] == "size":
                (ax, ay), fu, fv = self.drag[1:]
                self.drag = ("size", (ax + more, ay + more), fu, fv)
            elif self.drag and self.drag[0] == "rotate":
                self.drag = ("rotate", self.drag[1] + more, self.drag[2] + more, self.drag[3])
            act()
            cx, cy, *rest = self.state()
            ends.append((cx - more, cy - more, *rest))
            self.restore(kept)
        im.math = math
        return any(abs(p - q) > 1e-7 for end in ends for p, q in zip(end, ends[0]))


def script(steps=4200, seed=20261221):
    """What is done to the canvas, "=", and what 1.1.0 makes of it. Positions are
    from the canvas's corner, at 96 dpi. BOX is middle, width, height, angle.

        open W H CW CH SHAPE  another picture (W x H) in a canvas CW x CH, and a new
                              box ("free": of any shape)
        view ZOOM CX CY       the view is this from now on
        turn ANGLE = BOX      the panel turned the box; also "shape SHAPE = BOX"
        lock 0/1, gone        a save holds the box; there is no box any more
        at X Y = HIT CURSOR   the pointer moves there, no button held
        press X Y = HIT CURSOR          HIT "-": the picture's, not the box's
        to X Y SHIFT = CURSOR BOX       it moves with the button held
        up
        double X Y = HIT      the second press of a double click
        wheel X Y DELTA SHIFT CTRL = 0/1 BOX      1: the box took it
        key NAME SHIFT = 0/1 BOX
    """
    rng = random.Random(seed)
    lines, done, skipped = [], 0, 0
    c = Canvas()

    def cursor():
        return CURSORS[c.cursor().shape()]

    def box():
        return " ".join(map(num, c.state()))

    def step(what, act, says):
        """Do it and write it down, unless rounding decides what comes out."""
        nonlocal done, skipped
        c.paint()
        if c.decided_by_rounding(act):
            skipped += 1
            return
        before, c.passed = (c.zoom, c.cx, c.cy), False
        act()
        lines.append(what + (" = " + says() if says else ""))
        done += 1
        if (c.zoom, c.cx, c.cy) != before:
            view()

    def view():
        lines.append("view " + " ".join(map(num, (c.zoom, c.cx, c.cy))))

    def turned():
        angle = rng.choice([13, -30, 90, 45, 180, 0.004, 1e-7, round(rng.uniform(-180, 180), 1)])
        step(f"turn {angle}", lambda: c.box.set_angle(angle), box)

    def fresh():
        w, h = rng.choice(PICTURES)
        shape = None if rng.random() < 0.5 else rng.choice(SHAPES)
        c.resize(rng.choice([334, 900, 1280, 1920]), rng.choice([242, 640, 802]))
        c.release(), c.unsetCursor()
        c.store, c.box, c.locked = types.SimpleNamespace(width=w, height=h), im.CropBox(w, h, shape), False
        c.fit_view()
        lines.append(f"open {w} {h} {c.width()} {c.height()} {shape or 'free'}")
        view()
        if rng.random() < 0.5:
            turned()
        for _ in range(rng.randint(0, 3)):
            size = rng.uniform(0.2, 0.9)
            c.box.place(rng.uniform(0, w), rng.uniform(0, h), c.box.w * size)
        if rng.random() < 0.5:
            c.set_zoom(c.zoom * rng.choice([0.5, 2, 5, 64, 1000]), (rng.uniform(0, c.width()), rng.uniform(0, c.height())))
            view()
        lines.append("put = " + box())

    def somewhere():
        """A place where something is, or just beside it; or anywhere."""
        b, kind = c.box, rng.random()
        if b is None or kind < 0.12:
            return rng.randint(-30, c.width() + 30), rng.randint(-30, c.height() + 30)
        near = 14
        c.paint()
        if kind < 0.3:
            x, y = c.handle
        elif kind < 0.6:
            x, y = c.to_widget(*b.point(*rng.choice(b.CORNERS)[1:]))
        elif kind < 0.8:
            fu, fv = rng.choice(b.EDGES)[1:]
            along = rng.uniform(-1.05, 1.05)
            x, y = c.to_widget(*b.point(fu or along, fv or along))
            near = 8
        else:
            x, y = c.to_widget(*b.point(rng.uniform(-1.1, 1.1), rng.uniform(-1.1, 1.1)))
        x, y = x + rng.uniform(-near, near), y + rng.uniform(-near, near)
        return round(min(max(x, -5000), 5000)), round(min(max(y, -5000), 5000))

    def move(x, y):
        # (The hit is asked first: this event changes no box.)
        c.paint()
        hit = c.hit(x, y) or "-"
        step(f"at {x} {y}", lambda: c.mouse(Event.MouseMove, x, y, None), lambda: f"{hit} {cursor()}")

    def wheel(x, y):
        delta, shift, ctrl = rng.choice([120, -120]), rng.random() < 0.6, rng.random() < 0.5
        step(f"wheel {x} {y} {delta} {shift:d} {ctrl:d}", lambda: c.roll(x, y, delta, shift, ctrl),
             lambda: f"{not c.passed:d} {box()}")

    def key():
        name, shift = rng.choice(list(KEYS)), rng.random() < 0.4
        step(f"key {name} {shift:d}", lambda: c.type(name, shift), lambda: f"{not c.passed:d} {box()}")

    def drag():
        x, y = somewhere()
        move(x, y)
        hit = c.hit(x, y) or "-"
        step(f"press {x} {y}", lambda: c.mouse(Event.MouseButtonPress, x, y, True), lambda: f"{hit} {cursor()}")
        if hit != "-":
            for _ in range(rng.randint(1, 7)):
                shift, far = rng.random() < 0.3, rng.choice([5, 40, 400, 3000])
                x, y = x + rng.randint(-far, far), y + rng.randint(-far, far)
                step(f"to {x} {y} {shift:d}", lambda: c.mouse(Event.MouseMove, x, y, True, shift),
                     lambda: f"{cursor()} {box()}")
                now = rng.random()
                # (With a corner or edge of a free box held, a key can push 1.1.0's
                # box out of the picture: not to be compared.)
                if now < 0.12 and c.box and not (c.drag and c.drag[0] == "size" and c.box.free):
                    key()
                elif now < 0.14:
                    c.locked = True
                    lines.append("lock 1")
                elif now < 0.15:
                    c.box = None
                    lines.append("gone")
                elif now < 0.17 and c.box:
                    shape = rng.choice([1.5, None])
                    step(f"shape {shape or 'free'}", lambda: c.box.set_aspect(shape), box)
        step("up", lambda: c.mouse(Event.MouseButtonRelease, x, y, True), None)

    while done < steps:
        fresh()
        for _ in range(rng.randint(4, 12)):
            kind = rng.random()
            if kind < 0.5:
                drag()
            elif kind < 0.65:
                move(*somewhere())
            elif kind < 0.8:
                wheel(*somewhere())
            elif kind < 0.92:
                key()
            elif kind < 0.96:
                x, y = somewhere()
                c.paint()
                hit = c.hit(x, y) or "-"
                step(f"double {x} {y}", lambda: c.mouse(Event.MouseButtonDblClick, x, y, True), lambda: hit)
                assert c.passed == (hit == "-")
            elif c.box:
                turned()
            if c.locked and rng.random() < 0.5:
                c.locked = False
                lines.append("lock 0")
    print(f"{done:,} steps, {skipped} left out: rounding decides them")
    return lines


def shots():
    """1.1.0's drawings, over one colour, and the lines that say what of:

        shot NAME DPR CW CH ZOOM CX CY THIRDS FU FV FREE W H BOX

    (CW x CH logical pixels; FU, FV the trim line's place, 0 0: none.)"""
    lines = []
    for name, dpr, zoom, angle, free, thirds, safe in [
        ("near", 1, 3.0, 0, False, True, None),
        ("near_turned", 1, 3.0, 13, False, True, None),
        ("fit", 1, 0.3, 0, False, True, (0.85, 0.8)),
        ("fit_turned", 1, 0.3, 13, False, True, (0.85, 0.8)),
        ("far", 1, 0.1, 0, True, False, None),
        ("far_turned", 1, 0.1, 13, True, False, None),
        ("top", 1, 0.12, 0, True, True, None),
        ("print_144", 1.5, 0.45, 0, False, True, (0.85, 0.8)),
        ("free_192", 2, 0.6, 13, True, True, (0.85, 0.8)),
    ]:
        c = Canvas(dpr)
        c.resize(400, 300)
        w, h = 1200, 900
        c.store = types.SimpleNamespace(width=w, height=h)
        c.box = im.CropBox(w, h, None if free else 1.5)
        c.box.set_angle(angle)
        if free:
            c.box.w, c.box.h = c.box.w * 0.8, c.box.h * 0.7
            c.box.aspect = c.box.w / c.box.h
        c.box.place(631.3, 437.9, 97.0 if zoom == 3 else c.box.w * 0.83)
        c.zoom, c.cx, c.cy = zoom, 607.7, 451.4
        if name == "top":       # no room above for the handle
            c.box.largest()
            c.cy = 1240.0
        c.thirds, c.safe = thirds, safe
        image = QtGui.QImage(round(400 * dpr), round(300 * dpr), QtGui.QImage.Format.Format_RGB32)
        image.setDevicePixelRatio(dpr)
        image.fill(QtGui.QColor(90, 100, 110))
        c.paint(image)
        image.setDotsPerMeterX(0), image.setDotsPerMeterY(0)
        image.convertToFormat(QtGui.QImage.Format.Format_RGB888).save(os.path.join(SHOTS, f"qt_{name}.png"), "PNG", 0)
        b = c.box
        lines.append(f"shot {name} {num(dpr)} 400 300 " + " ".join(map(num, (zoom, c.cx, c.cy))) +
                     f" {thirds:d} " + " ".join(map(num, safe or (0, 0))) + f" {free:d} {w} {h} " +
                     " ".join(map(num, c.state())))
    return lines


app = QtWidgets.QApplication([])
os.makedirs(SHOTS, exist_ok=True)
text = "\n".join(script() + shots()) + "\n"
with open(os.path.join(HERE, "overlay.txt"), "w", encoding="utf-8", newline="\n") as f:
    f.write(text)
print(f"overlay.txt: {text.count(chr(10)):,} lines, {len(text):,} bytes")
shutil.rmtree(SCRATCH, True)
sys.stdout.flush()
os._exit(0)     # (Qt can crash on the way out)
