"""Writes `save.txt`, which the tests of `save.rs` compare with: what 1.1.0 asks,
offers and refuses in Export and "Save as", and what it then has saved.

    .venv\\Scripts\\python.exe native\\dfv_app\\src\\viewer\\tools\\tables\\make_save.py

Nothing appears on the screen: the program's window is made on Qt's "offscreen"
platform and never shown. It gets settings of its own, not the user's. Its dialogs
are answered here, and nothing is saved. The same table comes out each time.

The lines, in columns parted by tabs (\\n is a new line in a text). The first is
what is done:

    open W H BITS NAME      another picture
    crop 0/1 | mode MODE | format KEY | quality N 0/1 | srgb 0/1 | linear 0/1 |
    ppi TEXT | screen W|H | print W|H | scale N | put W H ANGLE (the box, in the
    middle)                 in the panel

    export NAME             Export, with NAME typed in its dialog ("": it is
                            closed; "=": the name offered)
    save_as NAME FILTER ANSWER
                            the same for "Save as", with the format FILTER chosen
                            in the list and the options answered: "N 0/1", "no",
                            or "=" (as they are)

Behind the last two is what the program did, one after the other:

    ask TITLE|FOLDER|NAME|FILTER...     a file dialog; the filter chosen first
                                        begins with "*"
    options TITLE|SUMMARY|QUALITY|LOSSLESS|NOTE
                                        ("-": the format has no lossless)
    box TEXT                            it says so, and that is all
    save NAME|FORMAT|MODE|QUALITY|LOSSLESS|COLOUR|LINEAR|BOX|SIZE|ANGLE|PPI
                                        it is saved; "-": not said
"""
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
sys.path.insert(0, ROOT)

from PySide6 import QtCore, QtWidgets     # noqa: E402

import deep_field_viewer as dfv     # noqa: E402
import imaging as im                # noqa: E402


class Settings(QtCore.QSettings):
    """In place of the user's own, which are in the registry."""

    def __init__(self, *_):
        super().__init__(os.path.join(SCRATCH, "settings.ini"), QtCore.QSettings.Format.IniFormat)


QtCore.QSettings = Settings
FOLDER = os.path.join(SCRATCH, "pictures")
DONE = []


def num(x):
    """All the digits of a number."""
    return "-" if x is None else repr(int(x)) if x == int(x) else repr(x)


def text(s):
    return s.replace("\n", "\\n")


class Program:
    def __init__(self):
        self.app = QtWidgets.QApplication([])
        self.name, self.filter, self.answer = "", None, "="
        QtWidgets.QMessageBox.critical = staticmethod(lambda parent, title, words: DONE.append("box " + text(words)))
        QtWidgets.QFileDialog.getSaveFileName = staticmethod(self.ask)
        dfv.SaveOptions.exec = lambda box: self.options(box)
        self.win = win = dfv.Main()
        assert win.settings.fileName().endswith("settings.ini") and win._panel()
        win.crop_action.setChecked(True)
        win.run_save = self.save

    def ask(self, parent, title, start, filters, chosen=None):
        folder, name = os.path.split(start)
        assert folder == FOLDER, folder
        filters = filters.split(";;")
        marked = ["*" + f if f == chosen else f for f in filters]
        DONE.append("|".join(["ask " + title, "=", name] + marked))
        if self.name == "":
            return "", ""
        wanted = name if self.name == "=" else self.name
        if title == "Export":
            picked = filters[0]
        else:
            picked = next(f for f in filters if f.endswith(f"(*{im.formats.SAVE[self.filter].ext})"))
        return os.path.join(FOLDER, wanted), picked

    def options(self, box):
        summary, *_ = [w.text() for w in box.findChildren(QtWidgets.QLabel)]
        note = [w.text() for w in box.findChildren(QtWidgets.QLabel) if w.styleSheet()]
        lossless = "-" if box.lossless.isHidden() else str(int(box.lossless.isChecked()))
        DONE.append("|".join(["options " + box.windowTitle(), text(summary), str(box.spin.value()), lossless, "".join(note)]))
        assert box.slider.value() == box.spin.value() and box.slider.isEnabled() == (lossless != "1")
        if self.answer == "no":
            return QtWidgets.QDialog.DialogCode.Rejected
        if self.answer != "=":
            quality, lossless = self.answer.split()
            box.spin.setValue(int(quality))
            if not box.lossless.isHidden():
                box.lossless.setChecked(lossless == "1")
        return QtWidgets.QDialog.DialogCode.Accepted

    def save(self, out, spec, mode, o):
        folder, name = os.path.split(out)
        assert folder == FOLDER, folder
        box, size = o.get("box"), o.get("out_size")
        lossless = o["lossless"] and spec.lossless
        DONE.append("|".join([
            "save " + name, spec.key, mode, str(o["quality"]), str(int(lossless)), o.get("colour", "auto"),
            str(int(o.get("linear", False))), " ".join(map(num, box)) if box else "-",
            "%d %d" % size if size else "-", num(o.get("angle", 0)), num(o.get("ppi_tag"))]))

    def open(self, width, height, bits, name):
        self.win.store = types.SimpleNamespace(
            width=width, height=height, path=os.path.join(FOLDER, name), bits=bits, profile=None, warning="", icc=None,
            grey=False)
        self.win.new_box()


# (Not the one that couldn't be written yet when the table was made, and that can be without loss now, which 1.1.0's can't.)
KEYS = [k for k in im.formats.SAVE if k != "jxr"]
LOSSY = [k for k in KEYS if im.formats.SAVE[k].quality]
NAMES = ["=", "=", "=", "new", "a new one", "v1.2", "new.JPG", "new.jpeg", "x.tif", "x.TIFF", "y.png", "z.webp", "q.jxl",
         "\u00dcn\u00ef \u732b", "p.pdf", "f.fits", "b.bmp", "g.gif", "a.avif", "", "i.ico", "t.tga", "m.ppm", "o.qoi"]
PICTURES = [(300, 200, 8, "photo.jpg"), (64, 64, 16, "M31.tif"), (200, 300, 8, "a.b.c.png"), (16384, 2, 8, "wide.tif"),
            (2, 65501, 8, "high.webp"), (30, 20, 16, "\u00dcn\u00ef \u732b.tiff"), (120, 80, 8, "X.JPG"),
            (99, 101, 8, "no_ending")]


def main(cases=900, seed=20261222):
    rng = random.Random(seed)
    p, lines = Program(), []
    win = p.win

    def note(what):
        lines.append("\t".join([what] + DONE))
        DONE.clear()

    def open_one(picture=None):
        w, h, bits, name = picture or rng.choice(PICTURES)
        p.open(w, h, bits, name)
        note(f"open {w} {h} {bits} {name}")

    def export(name):
        p.name = name
        win.start_export()
        note(f"export {name}")

    def save_as(name, key, answer):
        p.name, p.filter, p.answer = name, key, answer
        win.save_as()
        note(f"save_as {name}|{key}|{answer}")

    def own():
        """The picture's own name, as somebody might write it."""
        name = os.path.basename(win.store.path)
        return rng.choice([name, name.upper(), name.lower()])

    def setting():
        kind = rng.randrange(11)
        if kind == 0:
            on = rng.random() < 0.7
            win.crop_group.setChecked(on)
            note(f"crop {int(on)}")
        elif kind == 1:
            mode = rng.choice(["screen", "print", "free"])
            {"screen": win.rb_screen, "print": win.rb_print, "free": win.rb_free}[mode].setChecked(True)
            note(f"mode {mode}")
        elif kind in (2, 3):
            key = rng.choice(KEYS)
            win.fmt_box.setCurrentIndex(win.fmt_box.findData(key))
            note(f"format {key}")
        elif kind == 4 and win.fmt().quality:
            win.q_spin.setValue(rng.randint(1, 100))
            win.lossless_check.setChecked(win.fmt().lossless and rng.random() < 0.4)
            note(f"quality {win.q_spin.value()} {int(win.lossless_check.isChecked())}")
        elif kind == 5:
            win.colour_box.setCurrentIndex(rng.randrange(2))
            note(f"srgb {win.colour_box.currentIndex()}")
        elif kind == 6:
            on = rng.random() < 0.6
            if win.linear_check.isEnabled():
                win.linear_check.setChecked(on)
                note(f"linear {int(on)}")
        elif kind == 7:
            value = rng.choice(["72", "300", "10", "Native (no resampling)", "nothing"])
            win.ppi_box.setCurrentText(value)
            note(f"ppi {value}")
        elif kind == 8:
            w, h = rng.choice(["20", "100", "150", "640"]), rng.choice(["20", "90", "480"])
            win.sw_edit.setText(w), win.sh_edit.setText(h)
            win.on_screen_typed()
            note(f"screen {w}|{h}")
        elif kind == 9:
            w, h = rng.choice(["1", "2.5", "8"]), rng.choice(["1", "3"])
            win.w_edit.setText(w), win.h_edit.setText(h)
            win.on_size_typed()
            note(f"print {w}|{h}")
        elif kind == 10:
            value = rng.choice([100, 50, 37, 200])
            win.scale_spin.setValue(value)
            note(f"scale {value}")

    def put():
        box = win.canvas.box
        if box is None or box.sw < 20 or box.sh < 20:
            return
        w, h, angle = rng.randint(8, 19), rng.randint(8, 19), rng.choice([0, 0, 15, -7.25])
        box.cx, box.cy, box.w, box.h, box.angle, box.aspect = box.sw / 2, box.sh / 2, w, h, angle, w / h
        win.on_box_changed()
        note(f"put {w} {h} {angle}")

    open_one(PICTURES[0])
    # Every format once, as it is offered and as another one is typed.
    for key in KEYS:
        save_as("=" if key == "png" else "new", key, "=")
        save_as("=", key, "=")
    for key in LOSSY:
        save_as("n" + im.formats.SAVE[key].ext, "png", "no")
        save_as("n" + im.formats.SAVE[key].ext, "png", "55 1")
        save_as("n" + im.formats.SAVE[key].ext, "png", "=")
    for key in KEYS:
        win.fmt_box.setCurrentIndex(win.fmt_box.findData(key))
        note(f"format {key}")
        export("=")
    # Too large for a lossy WebP and for a lossless one.
    open_one(PICTURES[3])
    save_as("=", "webp", "90 1")
    save_as("w.webp", "webp", "90 0")
    while len(lines) < cases:
        kind = rng.random()
        if kind < 0.08:
            open_one()
        elif kind < 0.42:
            setting()
        elif kind < 0.50:
            put()
        elif kind < 0.72:
            export(own() if rng.random() < 0.1 else rng.choice(["=", "=", "=", "", "new" + win.fmt().ext, "NEW" + win.fmt().ext.upper()]))
        else:
            answer = rng.choice(["=", "=", "no", f"{rng.randint(1, 100)} {rng.randrange(2)}"])
            save_as(own() if rng.random() < 0.1 else rng.choice(NAMES), rng.choice(KEYS), answer)
    with open(os.path.join(HERE, "save.txt"), "w", encoding="utf-8", newline="\n") as f:
        f.write("\n".join(lines) + "\n")
    print(f"save.txt: {len(lines):,} lines")


main()
shutil.rmtree(SCRATCH, True)
sys.stdout.flush()
os._exit(0)     # (Qt can crash on the way out, with the program's own threads about)
