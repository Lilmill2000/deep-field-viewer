"""Writes `panel_steps.txt`, which the tests of `panel.rs` compare with: what
stands on 1.1.0's own panel, and what becomes of it when it is clicked, typed in
and turned with the wheel, and the crop box and the picture change under it.

    .venv\\Scripts\\python.exe native\\dfv_app\\src\\viewer\\tools\\tables\\make_panel.py

Nothing appears on the screen: the program's window is made on Qt's "offscreen"
platform. It gets settings of its own, not the user's. The same table comes out
each time. (With a number and a file behind the command: other steps, written there,
for the tests with DFV_STEPS=that file.)

The lines, in columns parted by tabs (\\n is a new line in a text):

    group WORDS, group? WORDS (with a tick)
    row     what stands in it, each with its kind before it: label, radio, button,
            tick, list, typed (a list that can be typed in), field, number, bar;
            "room" pushes the next one to the right
    items   the words before a list, then what is in it
    tip     the words of a control, then its tip
    do      a step (below) and the panel after it; "~" is what the line before has
            there

The columns of a step:
    what is done (I: a control's place among those in the rows, from 0)
        click I | pick I K (from an opened list) | wheel I NOTCHES | up I, down I (a
        number's arrows) | into I (a click, and all of the text selected) | keys TEXT |
        key NAME | leave (the keyboard goes to the picture) | open W H BITS PROFILE
        SRGB NAME | box CX CY W H ANGLE (it was dragged) | progress N | saved, failed
        (the save ends)
    what the panel asked the window for
    what the controls say: mode, print's W and H, its size, PPI, the screen's W and
        H, its name, scale, angle, crop, thirds, trim line, format, quality,
        lossless, colour, linear
    the box: middle, width, height, angle; nothing: there is none
    the read-outs: picture, size, note (its colour first), crop, about the format
    each control: 1 on, 0 off, - not shown; the groups' as the rows come
    the place of the one with the keyboard; "out": it has left the panel; "?": Qt
        moved it on by itself, because its control was switched off
    a save is under way 1, 0; the bar: percent, -1 for "nobody knows"
"""
import math
import os
import random
import re
import shutil
import sys
import tempfile
import threading
import types

# Before anything of the program: no screen, and no folder of the user's.
SCRATCH = tempfile.mkdtemp(prefix="dfv-tables-")
os.environ["QT_QPA_PLATFORM"] = "offscreen"
os.environ["LOCALAPPDATA"] = tempfile.tempdir = SCRATCH

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, *[os.pardir] * 6))
sys.path.insert(0, ROOT)

from PySide6 import QtCore, QtGui, QtWidgets     # noqa: E402
from PySide6.QtTest import QTest                 # noqa: E402

import deep_field_viewer as dfv     # noqa: E402
import imaging as im                # noqa: E402

dfv.im = im
Qt = QtCore.Qt
LEFT = Qt.MouseButton.LeftButton


class Settings(QtCore.QSettings):
    """In place of the user's own, which are in the registry."""

    def __init__(self, *_):
        super().__init__(os.path.join(SCRATCH, "settings.ini"), QtCore.QSettings.Format.IniFormat)


QtCore.QSettings = Settings


class Later:
    """A thread that does its work when the script says so."""
    work = None

    def __init__(self, target=None, **_):
        self.target = target

    def start(self):
        Later.work = self.target


KEYS = {"Tab": Qt.Key.Key_Tab, "Backtab": Qt.Key.Key_Backtab, "Enter": Qt.Key.Key_Return, "Space": Qt.Key.Key_Space,
        "Up": Qt.Key.Key_Up, "Down": Qt.Key.Key_Down, "Left": Qt.Key.Key_Left, "Right": Qt.Key.Key_Right,
        "PageUp": Qt.Key.Key_PageUp, "PageDown": Qt.Key.Key_PageDown, "Home": Qt.Key.Key_Home, "End": Qt.Key.Key_End,
        "Backspace": Qt.Key.Key_Backspace, "Delete": Qt.Key.Key_Delete}

INCHES = ["8.5", "11", "36", "24", "0.4", "100", "1200", "24.0000001", " 12", "1e2", "0.0001", "abc", "", "-3", "0",
          "8,5", "nan", "20", "30", "16", "40", "60"]
PIXELS = ["1920", "1080", "1080.7", "300", "3000", "65501", "40000", "3440", "1440", "1", "100", "0.5", "abc", "",
          "-7", "2560 ", "4e3", "768", "1366"]
PPIS = ["72", "119.9", "120", "150", "179", "181", "300.5", "3.5", "1e3", "2400", " 300", "0", "-5", "abc", "",
        "native", "NATIVE please", "8,5", "nan", "600"]
NUMBERS = {"scale": ["50", "12", "7", "400", "401", "0", "", "-5", "1000", "33"],
           "angle": ["3.4", "-3.45", "90", "180", "-180", "181", "0.5", "", "-", "12.345", "0", "-0.01", "45"],
           "quality": ["1", "50", "100", "101", "0", "", "75", "8", "-"]}
NAMES = ["M31.tif", "photo.jpeg", "a.b.c.png", "no_ending", "\u00dcn\u00ef \u732b.webp",
         "a_very_long_name_of_a_file_without_a_single_space_in_it_as_cameras_and_scanners_make_them.tif"]
PROFILES = [None, "sRGB IEC61966-2.1", "Adobe RGB (1998)", "Display P3"]
SIZES = [(1, 1), (64, 64), (1, 100_000), (100_000, 1), (40_000, 40_000), (300, 200), (4000, 3000), (6000, 4000),
         (3000, 4500), (12_345, 6789)]


def num(x):
    """All the digits of a number."""
    return repr(int(x)) if x == int(x) else repr(x)


class Panel:
    def __init__(self):
        self.calls, self.path, self.boxes = [], "", []
        self.app = QtWidgets.QApplication([])
        QtWidgets.QMessageBox.critical = staticmethod(lambda parent, title, text: self.boxes.append(text))
        dfv.Canvas.paintEvent = lambda *_: None     # (there is no picture to draw)
        dfv.windows_relaunch_info = lambda *_: None
        real = dfv.Main

        class Main(real):
            """It says what it was asked for. A preview isn't made, no file is opened."""
            def start_preview(this):
                self.calls.append("preview")

            def start_export(this):
                self.calls.append("export")
                super().start_export()

            def request_cancel(this):
                self.calls.append("cancel")
                super().request_cancel()

            def open_result(this):
                self.calls.append("open")

            def show_result(this):
                self.calls.append("show")

        self.win = win = Main()
        assert win.settings.fileName().endswith("settings.ini") and win._panel()
        dfv.threading = types.SimpleNamespace(**{**vars(threading), "Thread": Later})
        win.ask_save_path = lambda name, spec: self.path
        # The window's own keys: they are no matter of the panel's.
        for a in win.findChildren(QtGui.QAction):
            a.setShortcuts([])
        for s in win.findChildren(QtGui.QShortcut):
            s.setEnabled(False)
        win.ppi_box.setCompleter(None)      # (it fills in what is typed: not here)
        win.crop_action.trigger()
        # So wide that the longest name has room: 1.1.0 can't break one, and then the
        # whole panel slides to the side under the pointer.
        win.resize(2200, 1200)
        win.show()
        win.resizeDocks([win.dock], [1000], Qt.Orientation.Horizontal)
        win.activateWindow()
        self.app.processEvents()
        assert win.isActiveWindow() and win.dock.isVisible()
        self.walk()

    # -- what stands where

    def walk(self):
        """`rows` as the panel was built; `all`: its controls in that order."""
        win = self.win
        self.rows, self.all, self.groups = [], [], []
        outer = win.dock.widget().widget().layout()

        def row(items):
            self.rows.append(["row", *items])
            self.all += [w for w in items if w is not None]

        def through(layout):
            for i in range(layout.count()):
                item = layout.itemAt(i)
                if item.layout():
                    line = item.layout()
                    items = [line.itemAt(k).widget() for k in range(line.count())]
                    while items[-1] is None:
                        items.pop()
                    row(items)
                elif item.widget() is win.pages:
                    for k in range(win.pages.count()):
                        through(win.pages.widget(k).layout())
                elif item.widget():
                    row([item.widget()])

        for i in range(outer.count()):
            box = outer.itemAt(i).widget()
            if box is not None:
                self.rows.append(["group", box])
                self.groups.append(box)
                through(box.layout())
        self.place = {w: i for i, w in enumerate(self.all)}

    def kind(self, w):
        if w is None:
            return "room"
        for of, name in [(QtWidgets.QRadioButton, "radio"), (QtWidgets.QCheckBox, "tick"),
                         (QtWidgets.QAbstractButton, "button"), (QtWidgets.QLineEdit, "field"),
                         (QtWidgets.QAbstractSpinBox, "number"), (QtWidgets.QProgressBar, "bar"),
                         (QtWidgets.QLabel, "label")]:
            if isinstance(w, of):
                return name
        return "typed" if w.isEditable() else "list"

    def tip(self, words, w):
        text = w.toolTip()
        # (One is HTML: paragraphs, the first one bold.)
        text = re.sub("<[^>]*>", "", text.replace("</p><p>", "\n\n")) if text.startswith("<") else text
        return f"tip\t{words}\t" + text.replace("\n", "\\n")

    def describe(self):
        lines = []
        texts = {self.win.file_label, self.win.fmt_note, self.win.res_label, self.win.res_note, self.win.crop_label}
        for what, *items in self.rows:
            if what == "group":
                lines.append(f"group{'?' if items[0].isCheckable() else ''}\t{items[0].title()}")
                if items[0].toolTip():
                    lines.append(self.tip(items[0].title(), items[0]))
                continue
            # (Labels that say another thing each time are without words here.)
            says = [w.text() if isinstance(w, (QtWidgets.QLabel, QtWidgets.QAbstractButton)) and w not in texts else ""
                    for w in items]
            lines.append("\t".join(["row", *(f"{self.kind(w)} {text}".strip() for w, text in zip(items, says))]))
            for w, text, before in zip(items, says, ["", *says]):
                if isinstance(w, QtWidgets.QComboBox):
                    lines.append("\t".join(["items", before, *(w.itemText(i) for i in range(w.count()))]))
                elif w is not None and w.toolTip():
                    lines.append(self.tip(text, w))
        return lines

    # -- what it says

    def state(self):
        win = self.win
        colours = {dfv.GREEN: "good", dfv.AMBER: "warn", dfv.RED: "bad"}
        panel = win.dock.widget().widget()
        values = [win.mode(), win.w_edit.text(), win.h_edit.text(), win.size_box.currentText(), win.ppi_box.currentText(),
                  win.sw_edit.text(), win.sh_edit.text(), win.screen_box.currentText(), win.scale_spin.text(),
                  win.angle_spin.text(), *(str(int(t.isChecked())) for t in (win.crop_group, win.thirds_check, win.safe_check)),
                  win.fmt_box.currentData(), win.q_spin.text(), str(int(win.lossless_check.isChecked())),
                  str(win.colour_box.currentIndex()), str(int(win.linear_check.isChecked()))]
        b = win.canvas.box
        colour = re.search("#[0-9a-f]+", win.res_note.styleSheet())
        note = colours[colour[0]] + " " + win.res_note.text() if win.res_note.text() else ""

        def flag(w):
            return "-" if not w.isVisibleTo(panel) else "1" if w.isEnabled() else "0"

        flags = []
        for what, *items in self.rows:
            flags += [flag(w) for w in items if w is not None]
        focus = self.app.focusWidget()
        if focus is not None and isinstance(focus.parent(), QtWidgets.QComboBox):
            focus = focus.parent()
        where = "crop" if focus is win.crop_group else str(self.place[focus]) if focus in self.place else "out"
        bar = max(win.progress.value(), 0) if win.progress.maximum() else -1
        return ["|".join(values), " ".join(map(num, (b.cx, b.cy, b.w, b.h, b.angle))) if b else "",
                win.file_label.text(), win.res_label.text(), note, win.crop_label.text(), win.fmt_note.text(),
                "".join(flags), where, f"{int(win.busy)} {bar}"]

    # -- what is done with it

    def after(self):
        for _ in range(2):
            self.app.processEvents()

    def click(self, w):
        at = QtCore.QPoint(12, 9) if w is self.win.crop_group else \
            QtCore.QPoint(8, w.height() // 2) if isinstance(w, (QtWidgets.QCheckBox, QtWidgets.QRadioButton)) else \
            QtCore.QPoint(8, w.height() // 2) if isinstance(w, (QtWidgets.QLineEdit, QtWidgets.QAbstractSpinBox)) else \
            w.rect().center()
        QTest.mouseClick(w, LEFT, Qt.KeyboardModifier.NoModifier, at)

    def pick(self, w, k):
        QTest.mousePress(w, LEFT, Qt.KeyboardModifier.NoModifier, QtCore.QPoint(w.width() - 6, w.height() // 2))
        self.after()
        view = w.view()
        assert view.isVisible()
        view.setCurrentIndex(view.model().index(k, 0))
        QTest.keyClick(view, Qt.Key.Key_Return)
        self.after()
        assert not view.isVisible() and w.currentIndex() == k

    def roll(self, w, notches):
        # (As from the system, by way of the window: then it brings the keyboard too.)
        at = QtCore.QPointF(w.mapTo(self.win, w.rect().center()))
        QTest.wheelEvent(self.win.windowHandle(), at, QtCore.QPoint(0, 120 * notches))

    def arrow(self, w, up):
        option = QtWidgets.QStyleOptionSpinBox()
        w.initStyleOption(option)
        style = QtWidgets.QStyle
        part = style.SubControl.SC_SpinBoxUp if up else style.SubControl.SC_SpinBoxDown
        r = w.style().subControlRect(style.ComplexControl.CC_SpinBox, option, part, w)
        QTest.mouseClick(w, LEFT, Qt.KeyboardModifier.NoModifier, r.center())

    def typed_in(self):
        """The text where the keyboard is."""
        w = self.app.focusWidget()
        return w.text() if isinstance(w, (QtWidgets.QLineEdit, QtWidgets.QAbstractSpinBox)) else ""

    def press(self, name):
        QTest.keyClick(self.app.focusWidget(), KEYS[name])

    def open(self, w, h, bits, profile, srgb, name):
        """As `on_opened` does it with the panel (2041 to 2064)."""
        win = self.win
        win.store = types.SimpleNamespace(width=w, height=h, path="pics/" + name, bits=bits, profile=profile, warning="",
                                          icc=None, grey=False)
        win.canvas.colour = object() if srgb else None
        win.last_export = None
        win.view_btn.setEnabled(False), win.folder_btn.setEnabled(False), win.progress.setValue(0)
        win._describe_image()
        win.new_box()
        win.update_readout()

    def progress(self, percent):
        self.win.events.put(("progress", percent))
        self.win.tick()

    def ends(self, well):
        def export(store, out, **_):
            if not well:
                raise im.Cancelled()
            return dict(path=out, bytes=1000, width=10, height=10, ppi=96.0, seconds=0.1, colour="kept")

        im.export_image = export
        Later.work()
        self.win.tick()


def steps(p, seed, count=2400):
    rng = random.Random(seed)
    win = p.win
    lines, last = [], [None] * 10
    names = {name: p.place[w] for name, w in dict(
        resolution=win.rb_screen, print=win.rb_print, free=win.rb_free, size=win.size_box, w=win.w_edit, h=win.h_edit,
        ppi=win.ppi_box, screen=win.screen_box, sw=win.sw_edit, sh=win.sh_edit, scale=win.scale_spin, angle=win.angle_spin,
        thirds=win.thirds_check, safe=win.safe_check, format=win.fmt_box, quality=win.q_spin, lossless=win.lossless_check,
        colour=win.colour_box, linear=win.linear_check, about=win.linear_about, preview=win.preview_btn,
        export=win.export_btn, cancel=win.cancel_btn, open=win.view_btn, show=win.folder_btn).items()}
    buttons = {w.text(): i for i, w in enumerate(p.all) if isinstance(w, QtWidgets.QPushButton)}
    names |= dict(largest=buttons["Largest"], centre=buttons["Center"], level=buttons["Level"])
    names["swap"], names["swap2"] = [i for i, w in enumerate(p.all)
                                     if isinstance(w, QtWidgets.QPushButton) and w.text() == "Swap W/H"]
    # Where the keyboard is, as long as both know; what is typed there and doesn't count yet;
    # the text that was there when it came.
    at, half, was_there = None, False, ""

    def note(what):
        nonlocal last, at
        p.after()
        now = p.state()
        if at and at != "out" and not usable(at):
            at = None
        if at is None:
            now[8] = "?"
        calls = " ".join(p.calls)
        p.calls.clear(), p.boxes.clear()
        lines.append("\t".join(["do", what, calls] + ["~" if a == b else a.replace("\n", "\\n") for a, b in zip(now, last)]))
        last = now

    def usable(name):
        w = win.crop_group if name == "crop" else p.all[names[name]]
        return w.isVisibleTo(win) and w.isEnabled()

    def click(name):
        nonlocal at, half
        if name == "about" and half:
            key("Enter")            # (Qt's "?" doesn't take the keyboard, so what is typed would wait)
        w = win.crop_group if name == "crop" else p.all[names[name]]
        was = win.busy
        p.path = os.path.join(SCRATCH, "out") if rng.random() < 0.6 else ""     # (or the dialog is given up)
        p.click(w)
        at, half = (None if win.busy != was or name == "about" else name), False
        note(f"click {'crop' if name == 'crop' else names[name]}")

    def into(name):
        nonlocal at, half, was_there
        w = p.all[names[name]]
        edit = w if isinstance(w, QtWidgets.QLineEdit) else w.lineEdit()
        p.click(edit)
        QTest.keyClick(p.app.focusWidget(), Qt.Key.Key_A, Qt.KeyboardModifier.ControlModifier)
        at, half, was_there = name, False, p.typed_in()
        note(f"into {names[name]}")

    def keys(text):
        nonlocal half
        for c in text:
            QTest.keyClick(p.app.focusWidget(), c)
        half = True
        note(f"keys {text}")

    def key(name):
        nonlocal at, half, was_there
        before = p.typed_in()
        # (With nothing new typed, Enter opens the PPI's list here; there it does nothing.)
        if at is None or name == "Enter" and at == "ppi" and before == was_there:
            return
        was_there = before if name == "Enter" else was_there
        p.press(name)
        half = half and name in ("Left", "Right", "Home", "End", "Backspace", "Delete") or \
            name in ("Backspace", "Delete") and p.typed_in() != before
        focus = p.app.focusWidget()
        focus = focus.parent() if isinstance(focus.parent(), QtWidgets.QComboBox) else focus
        places = {i: n for n, i in names.items()}
        at = "crop" if focus is win.crop_group else places.get(p.place.get(focus))
        out = at is None
        at = at or "out"
        note(f"key {name}")
        at = None if out else at

    def of_the_text(text):
        """Typed over what is there."""
        if text:
            keys(text)
        else:
            key("Backspace")

    def to_the_picture():
        """The keyboard leaves the panel, as by a click on the picture: before its box is
        dragged, or another one opened."""
        nonlocal at, half
        if half:
            win.canvas.setFocus()
            at, half = "out", False
            note("leave")
            at = None

    def end_typing():
        """What is typed counts: by Enter, Tab, or a click elsewhere."""
        r = rng.random()
        if r < 0.35:
            key("Enter")
        elif r < 0.6:
            key(rng.choice(["Tab", "Backtab"]))
        elif r < 0.9:
            # (While a file is saved, those of the box are off here.)
            some = ("cancel", "linear") if win.busy else ("preview", "largest", "thirds", "level", "crop", "linear")
            click(rng.choice([n for n in some if usable(n)]))

    def known_ppi():
        """The PPI is one of the list, and Qt knows which."""
        return win.ppi_box.currentText() == win.ppi_box.itemText(win.ppi_box.currentIndex())

    def box():
        to_the_picture()
        b = win.canvas.box
        b.set_angle(rng.choice([b.angle, b.angle, 0, round(rng.uniform(-180, 180), 2), 3.4, 1e-7]))
        for _ in range(rng.randint(1, 3)):
            fu, fv = rng.choice(b.CORNERS + b.EDGES if b.free else b.CORNERS)[1:]
            (b.drag_free if b.free else b.drag_corner)(b.point(-fu, -fv), fu, fv, rng.uniform(-0.1, 1.1) * b.sw,
                                                       rng.uniform(-0.1, 1.1) * b.sh)
        win.on_box_changed()
        note("box " + " ".join(map(num, (b.cx, b.cy, b.w, b.h, b.angle))))

    def open_one():
        w, h = rng.choice(SIZES) if rng.random() < 0.7 else \
            (round(math.exp(rng.uniform(3, 10.6))), round(math.exp(rng.uniform(3, 10.6))))
        what = w, h, rng.choice([8, 8, 1, 12, 16]), rng.choice(PROFILES), int(rng.random() < 0.3), rng.choice(NAMES)
        to_the_picture()
        p.open(*what)
        note("open " + " ".join(str(v or "-").replace(" ", "_") if i == 3 else str(v) for i, v in enumerate(what)))

    def a_list(name):
        nonlocal at, half
        w = p.all[names[name]]
        at, half = name, False
        r = rng.random()
        if r < 0.55 or name == "ppi" and not known_ppi():
            k = rng.randrange(w.count())
            p.pick(w, k)
            note(f"pick {names[name]} {k}")
        elif r < 0.8:
            for _ in range(rng.choice([1, 1, 3])):
                # (Not beyond the end: there Qt's wheel doesn't bring the keyboard.)
                notch = -1 if w.currentIndex() == 0 else 1 if w.currentIndex() == w.count() - 1 else rng.choice([-1, 1])
                p.roll(w, notch)
                note(f"wheel {names[name]} {notch}")
        else:
            into(name) if name == "ppi" else p.pick(w, w.currentIndex()) or note(f"pick {names[name]} {w.currentIndex()}")
            for _ in range(rng.randint(1, 3)):
                key(rng.choice(["Up", "Down"] if name == "ppi" else ["Up", "Down", "Up", "Down", "PageUp", "PageDown", "Home", "End"]))

    def a_number(name):
        nonlocal at, half
        w = p.all[names[name]]
        r = rng.random()
        if r < 0.3:
            into(name)
            of_the_text(rng.choice(NUMBERS[name]))
            end_typing()
        elif r < 0.5:
            at, half = name, False
            notches = rng.choice([-1, 1, -1, 1, -3, 12])
            p.roll(w, notches)
            note(f"wheel {names[name]} {notches}")
        elif r < 0.8:
            at, half = name, False
            up = rng.random() < 0.5
            p.arrow(w, up)
            note(f"{'up' if up else 'down'} {names[name]}")
        else:
            # (When what is typed is no number, any of these puts the one before back here;
            # there not at the end, as with PageUp at the highest.)
            if half:
                key("Enter")
            into(name)
            for _ in range(rng.randint(1, 3)):
                key(rng.choice(["Up", "Down", "PageUp", "PageDown"]))

    def type_size(which, values):
        for name in which if rng.random() < 0.6 else rng.sample(which, 1):
            if not usable(name):    # (the crop was switched off after the first one)
                return
            into(name)
            of_the_text(rng.choice(values))
            if rng.random() < 0.7:
                end_typing()

    def while_busy():
        r = rng.random()
        if r < 0.4:
            percent = rng.choice([-1, 0, 7, 33, 50, 99, 100])
            p.progress(percent)
            note(f"progress {percent}")
        elif r < 0.6:
            rng.choice([lambda: a_list("format"), lambda: a_list("colour"),
                        lambda: usable("quality") and a_number("quality")])()
        elif r < 0.7:
            click("cancel")
        else:
            nonlocal at
            well = rng.random() < 0.6
            at = None
            p.ends(well)
            note("saved" if well else "failed")

    def anything():
        r = rng.random()
        if win.busy:
            return while_busy()
        if r < 0.05:
            open_one()
        elif r < 0.17 and win.canvas.box:
            box()
        elif r < 0.26:
            click("crop") if rng.random() < (0.25 if win.cropping() else 0.8) else None
        elif r < 0.33:
            a_list("format")
        elif r < 0.37 and usable("quality"):
            a_number("quality")
        elif r < 0.42:
            click(rng.choice([n for n in ("lossless", "linear", "thirds", "safe", "about", "largest", "centre", "level", "open",
                                          "show", "preview") if usable(n)]))
        elif r < 0.45:
            a_list("colour")
        elif r < 0.48:
            if usable("export"):
                click("export")
        elif r < 0.52 and at is not None:
            for _ in range(rng.randint(1, 4)):
                key(rng.choice(["Tab", "Tab", "Backtab"]))
        elif r < 0.55 and at in ("crop", "thirds", "safe", "linear", "lossless", "swap", "largest", "level", "resolution",
                                 "print", "free") and usable(at):
            # (Qt's radio buttons go by where they stand: not on from the last one, and not up.)
            key({"resolution": "Right", "print": rng.choice(["Left", "Right"]), "free": "Left"}.get(at, "Space"))
        elif not win.cropping():
            return
        elif r < 0.63:
            click(rng.choice(["resolution", "print", "print", "free"]))
        elif r < 0.7 and usable("angle"):
            a_number("angle")
        elif win.mode() == "free":
            a_number("scale")
        elif r < 0.75:
            click("swap" if win.mode() == "print" else "swap2")
        elif win.mode() == "print":
            rng.choice([lambda: a_list("size"), lambda: a_list("ppi"), lambda: type_size(["w", "h"], INCHES),
                        lambda: (into("ppi"), of_the_text(rng.choice(PPIS)), end_typing())])()
        else:
            rng.choice([lambda: a_list("screen"), lambda: type_size(["sw", "sh"], PIXELS)])()

    at = "crop"
    note("start")
    at = None
    click("crop"), click("print"), click("crop")    # (without a picture)
    open_one()
    while len(lines) < count:
        if half and rng.random() < 0.8:
            end_typing()
        anything()
    return lines


if __name__ == "__main__":
    p = Panel()
    seed, path = sys.argv[1:] or (20261222, os.path.join(HERE, "panel_steps.txt"))
    lines = p.describe() + steps(p, seed=int(seed))
    with open(path, "w", encoding="utf-8", newline="\n") as f:
        f.write("\n".join(lines) + "\n")
    print(f"panel_steps.txt: {len(lines):,} lines, {os.path.getsize(f.name):,} bytes")
    sys.stdout.flush()
    shutil.rmtree(SCRATCH, ignore_errors=True)
    os._exit(0)     # (Qt's own end takes a while and isn't needed)
