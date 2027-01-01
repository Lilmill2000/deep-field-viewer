"""Writes the tables the tests of `cropbox.rs`, `model.rs` and `words.rs`
compare with, from the Python program's own numbers and texts.

    .venv\\Scripts\\python.exe native\\dfv_app\\src\\viewer\\tools\\tables\\make.py

Nothing appears on the screen: the program's window is made on Qt's "offscreen"
platform and never shown. It gets settings of its own, not the user's. The same
tables come out each time.
"""
import math
import os
import random
import re
import shutil
import sys
import tempfile
import time
import types

# Before anything of the program: no screen, and no folder of the user's.
SCRATCH = tempfile.mkdtemp(prefix="dfv-tables-")
os.environ["QT_QPA_PLATFORM"] = "offscreen"
os.environ["LOCALAPPDATA"] = tempfile.tempdir = SCRATCH

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, *[os.pardir] * 6))
sys.path.insert(0, ROOT)

from PySide6 import QtCore, QtGui, QtWidgets     # noqa: E402

import deep_field_viewer as dfv     # noqa: E402
import imaging as im                # noqa: E402



class Settings(QtCore.QSettings):
    """In place of the user's own, which are in the registry."""

    def __init__(self, *_):
        super().__init__(os.path.join(SCRATCH, "settings.ini"), QtCore.QSettings.Format.IniFormat)


QtCore.QSettings = Settings

# Pictures at the ends of what there is, and usual ones.
SIZES = [(1, 1), (64, 64), (63, 65), (1, 100_000), (100_000, 1), (40_000, 40_000), (300, 200), (4000, 3000),
         (6000, 4000), (1366, 768), (12_345, 6789), (29_566, 14_321)]
SHAPES = [1.5, 2 / 3, 16 / 9, 9 / 16, 1.0, 3440 / 1440, 8.5 / 11, 48 / 96, 12.0, 0.05]


def write(name, lines):
    with open(os.path.join(HERE, name), "w", encoding="utf-8", newline="\n") as f:
        f.write("\n".join(lines) + "\n")
    print(f"{name}: {len(lines):,} lines, {os.path.getsize(os.path.join(HERE, name)):,} bytes")


class Math:
    """`math` with a cosine and sine that end differently, as another system's may."""

    def __init__(self, cos, sin):
        self.cos = lambda t: math.nextafter(math.cos(t), cos)
        self.sin = lambda t: math.nextafter(math.sin(t), sin)

    def __getattr__(self, name):
        return getattr(math, name)


OTHERS = [Math(cos, sin) for cos in (-math.inf, math.inf) for sin in (-math.inf, math.inf)]


def num(x):
    """All the digits of a number."""
    return repr(int(x)) if x == int(x) else repr(x)


def same_box(b):
    other = im.CropBox.__new__(im.CropBox)
    other.__dict__.update(b.__dict__)
    return other


def outcomes(b, act):
    """What becomes of a box by act(box, shift), as it is and as it might be:
    with the last digits of another system, and in a picture a hair larger or
    smaller all round. `shift` is where that one begins; it is taken off again."""
    hair = (b.sw + b.sh) * 1e-15
    for im.math, more in [(math, 0), *((other, 0) for other in OTHERS), (math, hair), (math, -hair)]:
        other = same_box(b)
        other.sw, other.sh, other.cx, other.cy = b.sw + 2 * more, b.sh + 2 * more, b.cx + more, b.cy + more
        act(other, more)
        yield other.cx - more, other.cy - more, other.w, other.h, other.angle
    im.math = math


def cropbox(steps=5000, seed=20261221):
    """cropbox.txt. A line is what is done, then "=" and what the box is then:
    its middle, width, height and angle. Each step starts from the numbers of
    the line before it.

        new SW SH ASPECT      a new box ("free": of any shape)
        grab FU FV            a corner or edge is taken hold of: where the one
                              across from it is stays the anchor, and the box as
                              it is what a turn starts from
        to X Y                it is dragged there
        hold ANGLE            it is turned from how it was
        turn ANGLE | move X Y | size FACTOR | shape ASPECT | largest | centre
        point FU FV = X Y, in X Y = 0 or 1, pixels = X Y W H
        output W H PW PH PPI = W H    (PPI 0: the crop's own)
    """
    rng = random.Random(seed)
    lines, done, skipped = [], 0, 0
    b = anchor = grip = keep = None

    def far(size):
        """Somewhere on the picture, or beyond its edge."""
        return round(rng.uniform(-0.3, 1.3) * size, 2)

    def act(b, what, args, shift=0):
        if what == "to":
            (b.drag_free if b.free else b.drag_corner)(
                [v + shift for v in anchor], *grip, *(v + shift for v in args))
        elif what == "hold":
            b.set_angle(args[0], keep=(keep[0] + shift, keep[1] + shift, keep[2]))
        elif what == "turn":
            b.set_angle(args[0])
        elif what == "move":
            b.place(*(v + shift for v in args), b.w)
        elif what == "size":
            b.place(b.cx, b.cy, b.w * args[0])
        elif what == "shape":
            b.set_aspect(None if args[0] == "free" else args[0])
        else:
            getattr(b, what)()

    def state(b):
        return b.cx, b.cy, b.w, b.h, b.angle

    def step(what, *args):
        """Do it and write it down, unless rounding decides what comes out."""
        nonlocal b, done, skipped
        first, *others = outcomes(b, lambda b, shift: act(b, what, args, shift))
        if any(abs(p - q) > 3e-10 for other in others for p, q in zip(first, other)):
            skipped += 1
            return
        after = same_box(b)
        act(after, what, args)
        b = after
        lines.append(" ".join([what, *(str(a) for a in args), "=", *(num(v) for v in state(b))]))
        done += what in ("to", "hold", "turn", "move")

    while done < steps:
        sw, sh = rng.choice(SIZES) if rng.random() < 0.6 else \
            (round(math.exp(rng.uniform(3, 10.6))), round(math.exp(rng.uniform(3, 10.6))))
        aspect = None if rng.random() < 0.45 else rng.choice(SHAPES)
        b = im.CropBox(sw, sh, aspect)
        lines.append(f"new {sw} {sh} {aspect or 'free'} = " + " ".join(num(v) for v in state(b)))
        for _ in range(rng.randint(3, 9)):
            kind = rng.random()
            if kind < 0.5:
                grip = rng.choice(b.CORNERS + b.EDGES if b.free else b.CORNERS)[1:]
                anchor, keep = b.point(-grip[0], -grip[1]), (b.cx, b.cy, b.w)
                lines.append(f"grab {grip[0]} {grip[1]}")
                for _ in range(rng.randint(1, 5)):
                    step("to", far(sw), far(sh))
            elif kind < 0.7:
                grip = (0, 1)
                anchor, keep = b.point(0, -1), (b.cx, b.cy, b.w)
                lines.append("grab 0 1")
                for _ in range(rng.randint(1, 4)):
                    step("hold", rng.choice([round(rng.uniform(-90, 270), 1), rng.randint(-6, 18) * 15]))
            elif kind < 0.77:
                step("turn", round(b.angle + rng.choice([0.5, -0.5, 0.1, -1.0, -b.angle, 180, 400]), 2))
            elif kind < 0.87:
                step("move", far(sw), far(sh))
            elif kind < 0.92:
                step("size", rng.choice([0.95, 1 / 0.95, 0.3, 4.0]))
            elif kind < 0.96:
                step("shape", rng.choice([*SHAPES, "free"]))
            else:
                step(rng.choice(["largest", "centre"]))
        fu, fv = rng.choice(b.CORNERS + b.EDGES)[1:]
        lines.append(f"point {fu} {fv} = " + " ".join(num(v) for v in b.point(fu, fv)))
        x, y = far(sw), far(sh)
        lines.append(f"in {x} {y} = {int(b.contains(x, y))}")
        if im.is_level(b.angle):
            lines.append("pixels = " + " ".join(str(v) for v in b.pixels()))

    for _ in range(300):
        w, h = round(math.exp(rng.uniform(0, 10.6)), 2), round(math.exp(rng.uniform(0, 10.6)), 2)
        pw, ph = rng.choice([8, 8.5, 10, 24, 36, 0.01, 11.69]), rng.choice([8, 11, 24, 36, 0.01, 8.27])
        ppi = rng.choice([None, 72, 180, 300, 1200, 0.1, w / pw, (w + 1) / pw])
        if ppi and rng.random() < 0.5:
            h = ph * ppi + rng.choice([-1.6, -1, 0, 0.5, 1, 2])
            h = max(h, 0.2)
        lines.append(f"output {w} {h!r} {pw} {ph} {ppi or 0!r} = %d %d" % im.output_size(w, h, pw, ph, ppi))
    print(f"{done:,} drags and turns, {skipped} left out: rounding decides them")
    write("cropbox.txt", lines)


class Panel:
    """The program's window with its crop panel, never shown. What it would ask
    or say in a box is kept instead."""

    def __init__(self):
        self.app = QtWidgets.QApplication.instance() or QtWidgets.QApplication([])
        self.boxes, self.asked = [], []
        QtWidgets.QMessageBox.critical = staticmethod(lambda parent, title, text: self.boxes.append(text))
        self.win = dfv.Main()
        assert self.win.settings.fileName().endswith("settings.ini") and self.win._panel()
        self.win.crop_action.setChecked(True)
        self.win.ask_save_path = lambda name, spec: self.asked.append(name)

    def open(self, width, height, path, **more):
        self.win.store = types.SimpleNamespace(**{**dict(
            width=width, height=height, path=path, bits=8, profile=None, warning="", icc=None, grey=False), **more})
        self.win.new_box()

    def pick(self, key):
        self.win.fmt_box.setCurrentIndex(self.win.fmt_box.findData(key))


INCHES = ["8.5", "11", "36", "24", "8.1234567", "0.4", "100", "1200", "13.333333", "24.0000001", " 12 ", "1e2", "0.0001",
          "1_0", "abc", "", "-3", "0", "8,5", "nan", "20", "30", "16"]
PIXELS = ["1920", "1080", "1080.7", "300", "169", "3000", "65501", "40000", "16384", "3440", "1440", "1", "100", "0.5",
          "abc", "", "-7", " 2560 ", "4e3"]
PPIS = ["72", "96", "119.9", "120", "150", "179", "181", "300.5", "3.5", "1e3", "2400", " 300 ", "0", "-5", "abc", "",
        "native", " NATIVE please", "8,5", "nan"]
FILES = ["pics/M31.tif", "photo.jpeg", "photo.jpg", "a.b.c.png", "no_ending", "\u00dcn\u00ef \u732b.webp", "X.JPG", "scan.tiff",
         "old.FITS", "with space .gif"]


def panel(p, cases=2800, seed=20261221):
    """panel.txt: what was done to the panel, and what it says then. Columns are
    parted by tabs; "~" is what the line before has there, and \\n a new line.

        done    open W H FILE | crop 0/1 | mode MODE | pick_size LABEL | print W|H |
                pick_screen LABEL | screen W|H | swap | ppi TEXT | scale N |
                format KEY | quality N 0/1 | safe 0/1 | turn ANGLE | largest |
                centre | drag FU FV X Y | put W H ANGLE (in the middle)
        fields  print's W|H|size picked, the screen's, whether "linear" can be
                ticked (? while there is no output: it stays as it was), quality,
                lossless, the trim line's place
        box     middle, width, height, angle; none without a crop
        crop, size, note (its colour first), and what Export does: the name it
        offers with "name:", or what it says instead
    """
    rng = random.Random(seed)
    win = p.win
    colours = {dfv.GREEN: "good", dfv.AMBER: "warn", dfv.RED: "bad"}
    lines, last = [], [None] * 6

    def said():
        box = win.canvas.box
        plan = win.output_plan() if box else ""
        lossless = win.lossless_check.isChecked()
        fields = [win.w_edit.text(), win.h_edit.text(), win.size_box.currentText(),
                  win.sw_edit.text(), win.sh_edit.text(), win.screen_box.currentText(),
                  "?" if plan and isinstance(plan, str) else str(int(win.linear_check.isEnabled())),
                  str(win.q_spin.value()), str(int(lossless)),
                  "%.6f %.6f" % win.canvas.safe if win.canvas.safe else ""]
        p.asked.clear(), p.boxes.clear()
        win.start_export()
        ended = [f"name:{n}" for n in p.asked] + p.boxes
        assert len(ended) == 1, ended
        note = colours[re.search("#[0-9a-f]+", win.res_note.styleSheet())[0]] + " " + win.res_note.text()
        place = " ".join(map(num, (box.cx, box.cy, box.w, box.h, box.angle))) if box else ""
        return ["|".join(fields), place, win.crop_label.text(), win.res_label.text(), note, ended[0]]

    def note(what):
        nonlocal last
        now = said()
        texts = [what] + ["~" if a == b else a.replace("\n", "\\n") for a, b in zip(now, last)]
        lines.append("\t".join(texts))
        last = now

    def open_one():
        w, h = rng.choice([*SIZES, (14_000, 12_000)]) if rng.random() < 0.7 else \
            (round(math.exp(rng.uniform(3, 10.6))), round(math.exp(rng.uniform(3, 10.6))))
        path = rng.choice(FILES)
        p.open(w, h, path)
        note(f"open {w} {h} {path}")

    prints = [win.w_edit, win.h_edit], win.on_size_typed
    screens = [win.sw_edit, win.sh_edit], win.on_screen_typed

    def typed(what, w, h):
        edits, taken = prints if what == "print" else screens
        edits[0].setText(w), edits[1].setText(h)
        taken()
        note(f"{what} {w}|{h}")

    def type_some(what, values):
        w, h = (edit.text() if rng.random() < 0.25 else rng.choice(values)
                for edit in (prints if what == "print" else screens)[0])
        typed(what, w, h)

    def picked(what, label=None):
        box, taken = (win.size_box, win.on_size_preset) if what == "pick_size" else \
            (win.screen_box, win.on_screen_preset)
        box.setCurrentIndex(rng.randrange(box.count()) if label is None else box.findText(label))
        taken()
        note(f"{what} {box.currentText()}")

    def mode(which):
        {"screen": win.rb_screen, "print": win.rb_print, "free": win.rb_free}[which].setChecked(True)
        note(f"mode {which}")

    def formatted(key):
        p.pick(key)
        note(f"format {key}")

    def ppi(text):
        win.ppi_box.setCurrentText(text)
        note(f"ppi {text}")

    def turn():
        angle = rng.choice([round(rng.uniform(-180, 180), 2), rng.randint(-12, 12) * 15, 0, 0, 1e-7, 0.004, -0.004, 0.1])
        win.with_box(lambda b: b.set_angle(angle))
        note(f"turn {angle}")

    def drag():
        box = win.canvas.box
        fu, fv = rng.choice(box.CORNERS + box.EDGES if box.free else box.CORNERS)[1:]
        x, y = round(rng.uniform(-0.1, 1.1) * box.sw, 2), round(rng.uniform(-0.1, 1.1) * box.sh, 2)
        anchor = box.point(-fu, -fv)

        def act(b, shift=0):
            (b.drag_free if b.free else b.drag_corner)([v + shift for v in anchor], fu, fv, x + shift, y + shift)

        first, *others = outcomes(box, act)
        if any(abs(p - q) > 1e-7 for other in others for p, q in zip(first, other)):
            return      # (rounding decides what comes out)
        win.with_box(act)
        note(f"drag {fu} {fv} {x} {y}")

    def quality():
        spec = win.fmt()
        if spec.quality:
            win.q_spin.setValue(rng.randint(1, 100))
            win.lossless_check.setChecked(spec.lossless and rng.random() < 0.4)
            note(f"quality {win.q_spin.value()} {int(win.lossless_check.isChecked())}")

    def crop(on):
        win.crop_group.setChecked(on)
        note(f"crop {int(on)}")

    def press(what):
        win.with_box(lambda b: getattr(b, what)())
        note(what)

    def put(w, h, angle):
        box = win.canvas.box
        box.cx, box.cy, box.w, box.h, box.angle, box.aspect = box.sw / 2, box.sh / 2, w, h, angle, w / h
        win.on_box_changed()
        note(f"put {w} {h} {angle}")

    # The places where one answer gives way to the next.
    p.open(20_000, 30_000, "x/edge.png")
    note("open 20000 30000 x/edge.png")
    crop(True)
    typed("screen", "19999", "20001")
    for key in ("qoi", "webp", "jpeg"):
        formatted(key)
    typed("screen", "20000", "20000")
    formatted("qoi")
    for w in ("16383", "16384", "65500", "65501"):
        typed("screen", w, "100")
        formatted("webp")
        formatted("jpeg")
    formatted("tiff")
    typed("screen", "20000", "20000")
    press("largest")
    for w in (20_000, 20_010, 20_019, 20_021, 20_030, 19_999, 19_981, 19_979):
        typed("screen", str(w), str(w))
    mode("free")
    for w, h, angle in ((100.5, 51.5, 10), (101.5, 50.5, 10), (0.4, 9.0, 10), (100.5, 51.5, 0), (99.4, 51.6, 0)):
        put(w, h, angle)
    mode("print")
    typed("print", "10", "10")
    picked("pick_size", "8 x 10")
    typed("print", "8", "10")
    picked("pick_size", "11 x 14")
    typed("print", "20", "30")
    press("largest")
    for text in ("1000", "1000.05", "1000.1", "1000.9", "1000.99", "1001.1", "1002", "999.95", "999", "119.95", "120.05",
                 "119.99", "180", "179.95", "179.99", "995", "990"):
        ppi(text)
    ppi("300")
    open_one()
    while len(lines) < cases:
        if win.canvas.box is None and rng.random() < 0.6:
            crop(True)
            continue
        kind, now = rng.random(), win.mode()
        if kind < 0.12:
            open_one()
        elif kind < 0.14:
            crop(rng.random() < 0.3)
        elif kind < 0.24:
            mode(rng.choice(["screen", "print", "free"]))
        elif kind < 0.38:
            formatted(rng.choice(list(im.formats.SAVE)))
        elif kind < 0.40:
            quality()
        elif kind < 0.41:
            win.safe_check.setChecked(rng.random() < 0.7)
            note(f"safe {int(win.safe_check.isChecked())}")
        elif win.canvas.box is None:
            continue
        elif kind < 0.52:
            turn()
        elif kind < 0.66:
            drag()
        elif kind < 0.70:
            press(rng.choice(["largest", "centre"]))
        elif now == "free":
            win.scale_spin.setValue(rng.choice([100, 50, 200, 99, 101, rng.randint(1, 400)]))
            note(f"scale {win.scale_spin.value()}")
        elif kind < 0.74:
            win.swap_orientation()
            note("swap")
        elif now == "screen":
            picked("pick_screen") if kind < 0.87 else type_some("screen", PIXELS)
        elif kind < 0.82:
            picked("pick_size")
        elif kind < 0.90:
            type_some("print", INCHES)
        else:
            ppi(rng.choice(PPIS + dfv.PPI_CHOICES * 2))
    write("panel.txt", lines)


def words(p):
    """words.txt: every text of the panel and of a save: what it is, a tab, the text."""
    win, save = p.win, im.formats.SAVE
    lines = []

    def add(what, text):
        lines.append(what + "\t" + text.replace("\n", "\\n"))

    # What stands on the panel before a picture is opened.
    texts, tips = set(), set()
    for widget in win.dock.findChildren(QtWidgets.QWidget):
        if isinstance(widget, (QtWidgets.QLabel, QtWidgets.QAbstractButton)) and widget is not win.fmt_note:
            texts.add(widget.text())
        elif isinstance(widget, QtWidgets.QGroupBox):
            texts.add(widget.title())
        elif isinstance(widget, QtWidgets.QComboBox) and widget is not win.fmt_box:
            texts.update(widget.itemText(i) for i in range(widget.count()))
        elif isinstance(widget, (QtWidgets.QSpinBox, QtWidgets.QDoubleSpinBox)):
            texts.add(widget.suffix())
        # (Paragraphs, as a tip without markup has them.)
        tips.add(re.sub("<[^>]*>", "", widget.toolTip().replace("</p><p>", "\n\n")))
    for text in sorted(texts - {""}):
        add("panel", text)
    for text in sorted(tips - {""}):
        add("tip", text)
    add("hint", dfv.CROP_HINT)

    for more, srgb in ((dict(), None), (dict(bits=16, profile="Display P3"), True), (dict(bits=12), None)):
        win.canvas.colour = srgb
        p.open(12345, 678, "x/a.tif", **more)
        win._describe_image()
        add("picture", win.file_label.text())
    win.canvas.colour = None

    # The dialogs that ask for a name, and the box for the quality.
    del win.ask_save_path
    asked = []
    QtWidgets.QFileDialog.getSaveFileName = staticmethod(
        lambda parent, title, start, filters, *_: (asked.append((title, filters)), ("", ""))[1])
    p.pick("tiff")
    win.crop_group.setChecked(False)
    win.start_export()
    win.save_as()
    add("export title", asked[0][0])
    add("export filter", asked[0][1])
    add("save as title", asked[1][0])
    summaries = []
    win.ask_save_options = lambda spec, summary: summaries.append(summary)
    for bits in (8, 16):
        win.store.bits = bits
        win.ask_save_as = lambda *_: ("x/new.webp", "")
        win.save_as()
        add("options", summaries[-1])
    dialog = dfv.SaveOptions(win, save["webp"], 90, False, "")
    add("options title", dialog.windowTitle())
    add("options lossless", dialog.lossless.text())
    for button in dialog.findChildren(QtWidgets.QPushButton):
        add("options button", button.text().replace("&", ""))
    assert win.refuse_overwrite("x/a.tif")
    add("overwrite", p.boxes[-1])
    win.crop_group.setChecked(True)
    win.canvas.box = None
    add("no box", win.preview_request())

    # Saves that end in every way there is.
    info = dict(path="x/new.tif", width=10800, height=7200, bytes=123_456_789, ppi=300.4, seconds=2.25, colour="kept sRGB")

    def save_one(what, spec, mode, ended):
        def export_image(*_, **__):
            if isinstance(ended, Exception):
                raise ended
            return ended
        win.store.path = "x/a.tif"
        im.export_image, whole = export_image, im.export_image
        win.run_save("x/new" + spec.ext, spec, mode, {})
        if what in ("saved", "saved print"):
            add(f"saving {spec.key}", win.msg.text())
        win.save_thread.join()
        win.tick()
        im.export_image = whole
        add(what, win.msg.text())

    save_one("saved", save["tiff"], "save", info)
    save_one("saved print", save["jxl"], "print", dict(info, ppi=1200.0, bytes=2 * 1024**3))
    save_one("saved big print", save["tiff"], "print", dict(info, bytes=2 * 1024**3 + 1))
    save_one("saved big", save["tiff"], "free", dict(info, bytes=5_555_555_555, seconds=61.05))
    save_one("saved small", save["tiff"], "save", dict(info, width=1, height=1, bytes=99, seconds=0.0))
    save_one("cancelled", save["tiff"], "save", im.Cancelled())
    save_one("not saved", save["tiff"], "save", ValueError("The reason is given in these words."))
    add("save failed", p.boxes[-1])

    def exec_(box):
        add("closing", box.text())
        add("closing more", box.informativeText())
        for button in box.buttons():
            add("closing button", button.text())

    QtWidgets.QMessageBox.exec = exec_
    ask = win.ask_close_during_save
    for key in ("tiff", "jxl"):
        win.busy, win.saving, win.save_part = True, save[key], "x/new" + save[key].ext + ".part"
        win.cancel.clear()
        win.request_cancel()
        add(f"cancelling {key}", win.msg.text())
        ask()
        for choice in ("finish", "stop"):
            win.ask_close_during_save = lambda: choice
            win.closeEvent(QtGui.QCloseEvent())
            add(f"closing {choice} {key}", win.msg.text())
    win.cancel.clear()
    win.saving = None
    win.request_cancel()
    add("cancelling a preview", win.msg.text())
    win.busy = False

    # Previews that end in every way there is, without a window and without files.
    win.preview_win = types.SimpleNamespace(show_result=lambda result: None, update_btn=win.preview_btn)
    dfv.describe_preview = lambda *_: dict(what="JPEG XL, quality 90")
    dfv.ScreenColour = types.SimpleNamespace(for_store=lambda store: None)
    im.ImageStore = types.SimpleNamespace(open=lambda path: types.SimpleNamespace(
        done=types.SimpleNamespace(wait=lambda seconds: True), error=None))
    p.pick("jxl")
    win.crop_group.setChecked(False)

    def preview_one(what, error=None):
        def export_image(*_, **__):
            if error:
                raise error
        im.export_image = export_image
        win.start_preview()
        if error is None:
            add("previewing", win.msg.text())
        while win.busy:
            time.sleep(0.01)
            win.tick()
        add(what, win.msg.text())

    preview_one("preview ready")
    preview_one("preview cancelled", im.Cancelled())
    preview_one("no preview", ValueError("The reason is given in these words."))
    add("preview failed", p.boxes[-1])
    for n in (0, 52428.8, 99_999.5, 1_234_567.89, 1024**3 - 1, 1024**3, 1024**3 + 0.5, 5_555_555_555, 5.5e12, 1.7e15):
        add(f"bytes {n!r}", dfv._fmt_bytes(n))

    def refuse(*_, **__):
        raise FileNotFoundError(2, "No such file or directory")

    os.startfile, dfv.subprocess.Popen = refuse, refuse
    win.last_export = "x/new.docx"
    win.open_result()
    add("cannot open", p.boxes[-1])
    win.show_result()
    add("cannot show", p.boxes[-1])
    write("words.txt", lines)


cropbox()
panel(Panel())
words(Panel())
shutil.rmtree(SCRATCH, True)
sys.stdout.flush()
os._exit(0)     # (Qt can crash on the way out, with the program's own threads about)
