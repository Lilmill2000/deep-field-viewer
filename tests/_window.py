"""Shared by the window tests: the app's window on Qt's offscreen platform, with
its settings and its preview cache in the scratch folder (never the registry or
the real cache), message boxes caught instead of shown, and helpers to wait for
things and to read back what was painted.

Import this before anything else of the app: it sets the environment Qt and the
engine read when they are first imported.
"""
import os
import sys
import tempfile
import time

os.environ.setdefault("QT_QPA_PLATFORM", "offscreen")
_scratch = tempfile.mkdtemp(prefix="dfv-window-")
os.environ["LOCALAPPDATA"] = _scratch           # the preview cache goes under here

sys.path.insert(0, os.environ.get("DFV_ENGINE") or os.path.dirname(os.path.dirname(os.path.abspath(__file__))))

from PySide6 import QtCore, QtGui, QtWidgets    # noqa: E402

QtCore.QSettings.setDefaultFormat(QtCore.QSettings.Format.IniFormat)
QtCore.QSettings.setPath(QtCore.QSettings.Format.IniFormat, QtCore.QSettings.Scope.UserScope, _scratch)

import deep_field_viewer as app_module          # noqa: E402

boxes = []      # the text of every message box the window wanted to show
QtWidgets.QMessageBox.critical = staticmethod(lambda parent, title, text: boxes.append(text))
# Closing a window during a save asks what to do (a box that would wait for ever
# offscreen): the tests stop the save. A test can answer otherwise for one window.
closing_asked = []
app_module.Main.ask_close_during_save = lambda self: (closing_asked.append(self), "stop")[1]

app = QtWidgets.QApplication.instance() or QtWidgets.QApplication([])
app.setStyle("Fusion")


def finish(*windows):
    """End a test file: close its windows and leave at once. (Leaving the usual
    way would take Qt down while the engine's daemon threads may still be
    about, which now and then crashes after every check has passed.)"""
    import shutil
    for win in windows:
        win.close()
    pump(0.05)
    shutil.rmtree(_scratch, True)
    tmp = sys.modules["_util"].TMP if "_util" in sys.modules else None
    if tmp:
        shutil.rmtree(tmp, True)
    sys.stdout.flush()
    sys.stderr.flush()
    os._exit(0)


def wait(condition, seconds=30):
    """Run the event loop until condition() is true; False if it never is."""
    end = time.perf_counter() + seconds
    while not condition() and time.perf_counter() < end:
        app.processEvents()
        time.sleep(0.002)
    return bool(condition())


def pump(seconds=0.05):
    wait(lambda: False, seconds)


def window(size=(900, 700), initial=None):
    """The main window, shown, at a known size."""
    win = app_module.Main(initial)
    win.resize(*size)
    win.show()
    pump(0.05)
    return win


def settled(win):
    """Nothing being opened and nothing still loading."""
    return win.pending_path is None and not win.loading


def open_in(win, path, seconds=30):
    """Open a file through the window and wait until it is loaded (or refused)."""
    win.open_path(path)
    assert wait(lambda: settled(win), seconds), f"{os.path.basename(path)}: never finished opening"
    return win.store


def painted(win):
    """What the picture area shows now, as an (h, w, 3) uint8 array."""
    import numpy as np
    image = win.canvas.grab().toImage().convertToFormat(QtGui.QImage.Format.Format_RGB888)
    rows = np.frombuffer(image.constBits(), np.uint8, image.sizeInBytes()).reshape(image.height(), image.bytesPerLine())
    return rows[:, :image.width() * 3].reshape(image.height(), image.width(), 3).copy()


def at(win, x, y):
    """Where image point (x, y) is in painted(win): (row, column)."""
    wx, wy = win.canvas.to_widget(x, y)
    ratio = win.canvas.devicePixelRatioF()
    return int(wy * ratio), int(wx * ratio)
