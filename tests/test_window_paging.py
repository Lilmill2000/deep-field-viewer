"""Paging and closing: a held PgDn opens one picture at a time and only the
newest asked for, each only once the loads it replaces have let go of their
memory; PgDn moves on past a file that won't open, and pages whatever the case
of the path; taking the crop box away mid-drag ends the drag; and a window
closed during a save asks, then closes when the save has ended, leaving no
unfinished file behind."""
import os
import threading
import time

import _window
from _window import app_module, boxes, open_in, pump, settled, wait

from PIL import Image
from PySide6.QtCore import QPoint, Qt
from PySide6.QtTest import QTest

from _util import TMP, im, photo, tmp

H, W = 120, 160
neighbour = app_module.neighbour
EXTS = im.formats.READ_EXTS


def folder(name, files):
    path = tmp(name)
    os.makedirs(path)
    for i, file in enumerate(files):
        if file.endswith(".txt"):
            with open(os.path.join(path, file), "w") as fh:
                fh.write("not a picture")
        elif file.endswith(".bad.png"):
            with open(os.path.join(path, file[:-len(".bad.png")] + ".png"), "wb") as fh:
                fh.write(b"\x89PNG\r\n\x1a\n" + b"not the rest of a PNG" * 20)
        else:
            Image.fromarray(photo(H, W, seed=i)).save(os.path.join(path, file))
    return path


# -- which picture is next --------------------------------------------------------------------
d = folder("names", ["a.png", "B.png", "c.tif", "notes.txt", "d.jpg"])
at = lambda name: os.path.join(d, name)
assert neighbour(at("a.png"), 1, EXTS) == at("B.png")
assert neighbour(at("a.png"), -1, EXTS) == at("d.jpg"), "it goes round at the ends"
assert neighbour(at("d.jpg"), 1, EXTS) == at("a.png")
# The path in another case than the folder has (a typed command line, a shortcut).
assert neighbour(at("A.PNG"), 1, EXTS) == at("B.png")
assert neighbour(at("b.PNG"), -1, EXTS) == at("a.png")
# A name that isn't in the folder (deleted, renamed): from where it would be.
assert neighbour(at("bb.png"), 1, EXTS) == at("c.tif")
assert neighbour(at("bb.png"), -1, EXTS) == at("B.png")
assert neighbour(at("zz.png"), 1, EXTS) == at("a.png")
assert neighbour(at("0.png"), -1, EXTS) == at("d.jpg")
one = folder("one", ["only.png"])
assert neighbour(os.path.join(one, "only.png"), 1, EXTS) is None
assert neighbour(os.path.join(one, "ONLY.PNG"), 1, EXTS) is None
assert neighbour(os.path.join(tmp("nowhere"), "x.png"), 1, EXTS) is None
print("next picture: in name order, round at the ends, any case, from where a missing one would be")

# -- PgDn moves on past a file that won't open ---------------------------------------------------
win = _window.window()
d = folder("stuck", ["a.png", "b.bad.png", "c.png", "d.png"])
open_in(win, os.path.join(d, "a.png"))
win.open_neighbour(1)
assert wait(lambda: settled(win) and boxes, 20)
assert len(boxes) == 1 and boxes[0].startswith("Can't open b.png:"), boxes
assert os.path.basename(win.store.path) == "a.png"      # the picture on screen stays
boxes.clear()
win.open_neighbour(1)
assert wait(lambda: settled(win) and os.path.basename(win.store.path) == "c.png", 20), win.store.path
assert not boxes, boxes
win.open_neighbour(-1)        # and back: b again, then a
assert wait(lambda: settled(win) and boxes, 20)
boxes.clear()
win.open_neighbour(-1)
assert wait(lambda: settled(win) and os.path.basename(win.store.path) == "a.png", 20)
assert not boxes
# Opened as A.PNG when the folder has a.png: PgDn still pages.
open_in(win, os.path.join(d, "A.PNG"))
win.open_neighbour(-1)
assert wait(lambda: settled(win) and os.path.basename(win.store.path) == "d.png", 20), win.store.path
print("paging: moves on past a file that won't open; pages a path in another case")

# -- a held PgDn ------------------------------------------------------------------------------
# Every load here goes on for a while after it has been told to stop, the way a
# decoder that takes a file whole does. The keyboard repeats a held key about 30
# times a second.
LINGER = 0.25
d = folder("held", [f"p{i:02d}.png" for i in range(12)])
open_in(win, os.path.join(d, "p00.png"))
made, opening, problems = [], [0, 0], []
real_open, real_load = im.ImageStore.open.__func__, im.ImageStore._load


def counted(cls, path, *a, **kw):
    opening[0] += 1
    opening[1] = max(opening[1], opening[0])
    try:
        # Nothing told to stop may still be loading when the next picture is budgeted.
        still = [os.path.basename(s.path) for s in made if s.cancelled and not s.done.is_set()]
        if still:
            problems.append(f"{os.path.basename(path)} opened while {still} still loading")
        time.sleep(0.03)
        store = real_open(cls, path, *a, **kw)
        made.append(store)
        return store
    finally:
        opening[0] -= 1


def lingering(self, plan, workers):
    time.sleep(LINGER)        # can't be interrupted
    real_load(self, plan, workers)


im.ImageStore.open = classmethod(counted)
im.ImageStore._load = lingering
try:
    for press in range(30):
        win.open_neighbour(1)
        pump(0.033)
    assert wait(lambda: settled(win), 30)
    pump(LINGER * 2)
finally:
    im.ImageStore.open, im.ImageStore._load = classmethod(real_open), real_load
assert os.path.basename(win.store.path) == "p06.png", win.store.path     # 30 on from p00, in 12
assert opening[1] == 1, f"{opening[1]} pictures were being opened at once"
assert len(made) < 15, f"{len(made)} of the 30 pictures passed over were opened"
assert not problems, problems
assert not boxes, boxes
assert win.store.top == 0 and win.store.error is None and not win.store.cancelled
assert not win._opening and not [s for s in win._retiring if not s.done.is_set()]
print(f"held PgDn: 30 presses, {len(made)} opened, one at a time, each after the loads it replaced "
      f"had stopped; landed on the right picture")

# -- the crop box taken away mid-drag -----------------------------------------------------------
errors = []
real_hook = app_module.sys.excepthook
app_module.sys.excepthook = lambda kind, value, tb: (errors.append(value), real_hook(kind, value, tb))
canvas = win.canvas


def box_middle():
    x, y = canvas.to_widget(canvas.box.cx, canvas.box.cy)
    return QPoint(round(x), round(y))


for key in (Qt.Key.Key_C, Qt.Key.Key_Escape):
    win.crop_action.trigger()
    pump(0.1)
    assert win.canvas.box is not None
    middle = box_middle()
    QTest.mousePress(canvas, Qt.MouseButton.LeftButton, Qt.KeyboardModifier.NoModifier, middle)
    assert canvas.drag and canvas.drag[0] == "move", canvas.drag
    QTest.keyClick(win, key)
    pump(0.05)
    assert canvas.box is None and not win.crop_on()
    for step in range(1, 4):
        canvas.move(middle.x() + 10 * step, middle.y() + 5 * step)      # (raises straight here, if it does)
        QTest.mouseMove(canvas, middle + QPoint(10 * step, 5 * step))
    pump(0.05)
    QTest.mouseRelease(canvas, Qt.MouseButton.LeftButton, Qt.KeyboardModifier.NoModifier, middle)
    assert canvas.drag is None and not errors, errors
# A box fixed by a save in progress isn't reshaped by a drag either.
win.crop_action.trigger()
pump(0.1)
middle = box_middle()
before = canvas.box.as_tuple()
canvas.press(middle.x(), middle.y())
canvas.locked = True
canvas.move(middle.x() + 40, middle.y() + 20)
canvas.locked = False
assert canvas.box.as_tuple() == before and canvas.drag is None
win.crop_action.trigger()
app_module.sys.excepthook = real_hook
print("crop box: taken away (C, Esc) or fixed mid-drag, the drag ends; no errors")

# -- closing during a save ----------------------------------------------------------------------
# A stand-in for export_image: writes its .part bit by bit until told to stop
# (then removes it) or done (then renames it); `stoppable` False waits for the end
# either way, as an encoder that takes the picture in one go does.
real_export = im.export_image


def slow_export(store, out, cancel=None, on_progress=None, seconds=0.6, stoppable=True, **kw):
    part = im.formats.long_path(out) + ".part"
    with open(part, "wb") as fh:
        for _ in range(int(seconds / 0.02)):
            if stoppable and cancel.is_set():
                break
            fh.write(b"x" * 1000)
            time.sleep(0.02)
    if cancel.is_set():
        os.remove(part)
        raise im.Cancelled()
    os.replace(part, out)
    return {"path": out, "bytes": os.path.getsize(out), "width": 1, "height": 1, "ppi": 96,
            "seconds": seconds, "colour": "none"}


def save_then_close(answer, name, stoppable=True):
    """Start a save, close the window during it answering `answer`; the window and the file after."""
    win = _window.window()
    open_in(win, os.path.join(d, "p01.png"))
    win._panel()
    win.ask_close_during_save = lambda: answer
    spec = im.formats.SAVE["png"]
    out = os.path.join(TMP, name)
    im.export_image = lambda *a, **kw: slow_export(*a, stoppable=stoppable, **kw)
    try:
        win.run_save(out, spec, "save", {})
        pump(0.1)
        assert win.busy
        win.close()
        assert win.isVisible() and win.busy, "the window went with the save still running"
        status = win.msg.text()
        assert wait(lambda: not win.busy, 10)
        pump(0.1)
    finally:
        im.export_image = real_export
    return win, out, status


win2, out, status = save_then_close("stop", "stopped.png")
assert not win2.isVisible(), "the window didn't close when the save had stopped"
assert not os.path.exists(out) and not os.path.exists(out + ".part")
assert status.startswith("Cancelling") and "closes" in status, status
win2, out, status = save_then_close("finish", "finished.png")
assert not win2.isVisible() and os.path.getsize(out) > 0 and not os.path.exists(out + ".part")
assert "closes when it is saved" in status, status
win2, out, status = save_then_close(None, "kept.png")
assert win2.isVisible() and os.path.getsize(out) > 0, "kept open, the save goes on"
assert not win2.close_after_save
win2.close()
assert not win2.isVisible()
assert not boxes, boxes
print("closing during a save: asks; stop: closes once stopped, nothing left; finish: closes once saved; "
      "keep: stays")

# At exit with a save still running some other way: it is stopped and its .part goes.
gate = threading.Event()
part = tmp("left.png.part")
with open(part, "wb") as fh:
    fh.write(b"x" * 100)
win2.save_thread = threading.Thread(target=lambda: gate.wait(5), daemon=True)
win2.save_part = part
win2.cancel.clear()
win2.save_thread.start()
started = time.perf_counter()
win2.leave_no_part(seconds=0.3)
assert win2.cancel.is_set() and not os.path.exists(part) and time.perf_counter() - started < 2
gate.set()
win2.save_thread = None
print("at exit: a save still running is stopped and its unfinished file removed")

_window.finish(win)
