"""Deep Field Viewer

A fast viewer for very large images, with a crop tool that exports a print
(inches at a chosen PPI) or a screen-sized picture, the crop box turned to
any angle.

    pythonw deep_field_viewer.py [image]

The image is decoded into RAM on every CPU core (see imaging.py), so zooming,
panning and exporting never go back to the file.
"""

import math
import os
import queue
import re
import subprocess
import sys
import threading
import time
import traceback

from PySide6 import QtCore, QtGui, QtWidgets
from PySide6.QtCore import QPointF, QRectF, Qt

import previews

APP_NAME = "Deep Field Viewer"
__version__ = "1.1.0"
FROZEN = getattr(sys, "frozen", False)  # running as the packaged exe
HERE = os.path.dirname(os.path.abspath(__file__))  # where icon.ico sits, packaged or not
DATA_DIR = os.path.join(os.environ.get("LOCALAPPDATA", os.path.expanduser("~")), "DeepFieldViewer")
UPLOAD_LIMIT = 2 * 1024**3  # a common print-lab upload limit
SAFE_MARGIN_IN = 0.25       # labs trim the edges: keep important things 1/4" in
PPI_MIN_OK = 120            # print labs commonly warn below this
PPI_RECOMMENDED = 180       # a common recommended minimum
SCREEN_PPI_TAG = 96         # what a wallpaper file says its resolution is; screens ignore it
MAX_ZOOM = 64.0

SIZES = ["8 x 10", "8 x 12", "11 x 14", "12 x 18", "16 x 20", "16 x 24",
         "20 x 30", "24 x 36", "24 x 48", "30 x 40", "30 x 45", "32 x 48",
         "40 x 60", "48 x 72", "48 x 96"]
PPI_CHOICES = ["180", "240", "300", "360", "450", "600", "720", "900", "1200",
               "Native (no resampling)"]
SCREENS = [("1920 x 1080", "Full HD"), ("2560 x 1440", "QHD"), ("3840 x 2160", "4K UHD"),
           ("5120 x 2880", "5K"), ("7680 x 4320", "8K"), ("1920 x 1200", "16:10"),
           ("2560 x 1600", "16:10"), ("3440 x 1440", "ultrawide"),
           ("5120 x 1440", "super ultrawide"), ("1366 x 768", "laptop"),
           ("1080 x 1920", "portrait / phone")]
COLOUR_MODES = ["Auto (keep sRGB / Adobe RGB)", "Convert to sRGB"]

VIEW_HINT = ("Scroll to zoom  ·  drag to pan  ·  double-click for 100% / fit  ·  F fit, 1 = 100%  ·  "
             "C crop tool  ·  Ctrl+S save as another format  ·  PgUp / PgDn other images")
CROP_HINT = ("Drag the box to move it, a corner to resize, the round handle to turn it "
             "(Shift snaps to 15°)  ·  drag outside the box to pan  ·  scroll zooms, "
             "Shift+scroll resizes the box, Ctrl+scroll turns it  ·  arrow keys nudge")

RED, AMBER, GREEN = "#ff6b6b", "#e3b341", "#56d364"

im = None  # the imaging module: set by ENGINE.get()


class Engine:
    """imaging.py (numpy and all) takes longer to import than the window takes
    to build, so it is imported on a thread of its own, started first thing in
    main(). Nothing on the way to an empty window needs it."""

    def __init__(self):
        self._ready = threading.Event()
        self._lock = threading.Lock()
        self._started = False
        self._module = self._error = None

    def start(self):
        with self._lock:
            if self._started:
                return
            self._started = True
        threading.Thread(target=self._load, daemon=True).start()

    def _load(self):
        try:
            import imaging
            self._module = imaging
        except BaseException as exc:
            self._error = exc
        self._ready.set()

    def get(self):
        """The module, waiting for its import to finish if need be."""
        global im
        self.start()
        self._ready.wait()
        if self._error is not None:
            raise self._error
        im = self._module
        return im


ENGINE = Engine()


# ---------------------------------------------------------------------------
# What the user is told when something goes wrong
# ---------------------------------------------------------------------------

_NO_MEMORY = {
    "open": "There isn't enough free memory to open this picture. Close other programs or other "
            "pictures and try again.",
    "read": "The computer ran out of free memory while this picture was loading. Close other "
            "programs or other pictures and open it again.",
    "save": "There isn't enough free memory to save this. Close other programs and try again, or "
            "save as TIFF or PNG, which need very little.",
}
_UNEXPECTED = {
    "open": "This file couldn't be opened. It may be damaged, or of a kind this viewer can't read: "
            "try opening it in the program that made it and saving it again as a TIFF or PNG.",
    "read": "This file couldn't be read all the way through, so it can't be shown. It is probably "
            "damaged or incomplete: get a fresh copy of it if you can.",
    "save": "The file couldn't be written, so nothing was saved. Try again; if it happens again, "
            "save in another format or to another folder.",
    "start": "A part of this program couldn't be started, so it can't open or save pictures. "
             "Install Deep Field Viewer again to repair it.",
}
_DISK_FULL = ("The disk is full, so the file couldn't be saved. Free some space on it, or save to "
              "another drive.")


def plain_words(exc, doing):
    """What to tell the user about an exception: what went wrong and what to do.
    `doing` is "open", "read" (the pixels, after opening), "save" or "start".

    The engine words its own refusals for the user, as whole sentences in a
    ValueError or a file error, and those are passed on as they are. Anything
    else is a library's or Windows' own text, which is never shown by itself:
    it follows a plain line, in brackets, for whoever is asked to help."""
    if isinstance(exc, MemoryError):
        return _NO_MEMORY.get(doing, _NO_MEMORY["open"])
    text = str(exc).strip()
    system = getattr(exc, "errno", None) is not None     # an error from Windows, in Windows' words
    first = text.split("\n")[0].rstrip()                 # (the readers' own words may follow the engine's)
    # The engine's sentences end with a full stop; a library's remarks
    # ("cannot reshape array of size 5 into shape (2,3)") hardly ever do.
    if isinstance(exc, (ValueError, OSError)) and not system and first.endswith(".") and len(first.split()) > 3:
        return text
    said = (exc.strerror if system else None) or " ".join(text.split()) or type(exc).__name__
    low = said.lower()
    if doing == "save" and (getattr(exc, "errno", None) == 28 or getattr(exc, "winerror", None) in (39, 112)
                            or "no space left" in low or "not enough space" in low):
        return _DISK_FULL
    if len(said) > 300:
        said = said[:300] + "…"
    who = {"save": "What the writer said", "start": "What went wrong"}.get(doing, "What the reader said")
    return f"{_UNEXPECTED[doing]}\n({who}: {said})"


def neighbour(path, step, exts):
    """The picture `step` places from `path` among the files of its folder
    whose names end in one of `exts`, in name order, going round at the ends;
    None when there is no other. Names are matched the way Windows matches
    them, whatever their case; a name that isn't in the folder (deleted,
    renamed, or given in its short 8.3 form) is stepped from where it would be."""
    import bisect
    folder, name = os.path.split(path)
    try:
        names = sorted((n for n in os.listdir(folder) if n.lower().endswith(exts)), key=str.lower)
    except OSError:
        return None
    keys = [n.lower() for n in names]
    if name in names or name.lower() in keys:
        if len(names) < 2:
            return None
        at = names.index(name) if name in names else keys.index(name.lower())
    elif names:
        # Not there: the next is the first name that sorts after it, the
        # previous the last one before it.
        at = bisect.bisect_left(keys, name.lower()) - (1 if step > 0 else 0)
    else:
        return None
    return os.path.join(folder, names[(at + step) % len(names)])


# ---------------------------------------------------------------------------
# Colours on the screen
# ---------------------------------------------------------------------------

_SRGB_AGREE = 2         # levels Qt's colours may be from LittleCMS's for Qt to do the converting
_TABLE_THREADS = 8      # more than this many gains nothing: memory is the limit (measured)
_table_pool = None


def _through_table(image, table, mask):
    """Replace every pixel of a QImage (Format_RGB32) by table[pixel & mask], in place.

    This is the slow way to convert colours (numpy: 13 to 25 ms for a 3840 x
    2160 view on eight threads, against 3 ms for Qt's own transform), used
    only for profiles Qt can't be trusted with. A native routine doing the
    same look-up would be several times faster."""
    global _table_pool
    np = im.np
    height, width = image.height(), image.width()
    pixels = np.frombuffer(image.bits(), np.uint32, height * width).reshape(height, width)

    def rows(y0):
        block = pixels[y0:y0 + step]
        np.take(table, block & mask, out=block, mode="clip")

    step = max(64, -(-height // _TABLE_THREADS))
    starts = range(0, height, step)
    if len(starts) == 1:
        rows(0)
        return
    if _table_pool is None:
        from concurrent.futures import ThreadPoolExecutor
        _table_pool = ThreadPoolExecutor(_TABLE_THREADS, thread_name_prefix="colour")
    list(_table_pool.map(rows, starts))


class ScreenColour:
    """Brings what is painted of a picture to sRGB when its colour profile says
    its numbers mean something else (Adobe RGB, Display P3, a grey gamma), so
    that the screen shows what a save writes: export converts the same
    pictures the same way (imaging.needs_srgb is the one test for both).

    The picture's own numbers stay as they are in memory. Only the screenful
    being painted is converted, after it has been scaled to the view, by one
    of three means chosen once for each picture:

      "qt"     Qt's colour transform: 3 ms for 3840 x 2160, on all cores.
               Trusted only after it has agreed with LittleCMS (which export
               uses) on colours from all over the cube; it does for the usual
               profiles, which are three primaries and a curve.
      "greys"  a table of 256 from LittleCMS, for a grey picture with a grey
               profile (Qt is up to 10 levels out on a linear one).
      "table"  a table of all 16.7 million colours from LittleCMS, for
               profiles that are themselves tables, where Qt reads a different
               table from the one export uses. Slower: see _through_table.
    """

    def __init__(self, means, name, transform=None, table=None):
        self.means, self.name, self.transform, self.table = means, name, transform, table
        self.note = f"{name}, shown as sRGB"    # for the status line

    @classmethod
    def for_store(cls, store):
        """The conversion a loaded picture needs, or None when its numbers are
        sRGB already or its profile can't be used (export leaves those alone
        too). Takes a moment the first time (it brings in the colour engine)
        and a third of a second for a "table": call it off the UI thread."""
        icc, grey = store.icc, store.grey
        if not im.needs_srgb(icc, grey):
            return None
        np = im.np
        name = store.profile or "colour profile"
        if grey and bytes(icc[16:20]) == b"GRAY":
            out = cls._littlecms(icc, np.arange(256, dtype=np.uint8)[None, :], "L")[0].astype(np.uint32)
            return cls("greys", name, table=0xFF000000 | (out[:, 0] << 16) | (out[:, 1] << 8) | out[:, 2])
        steps = np.linspace(0, 255, 17).round().astype(np.uint8)
        probe = np.ascontiguousarray(np.stack(np.meshgrid(steps, steps, steps, indexing="ij"), -1).reshape(1, -1, 3))
        want = cls._littlecms(icc, probe, "RGB")
        space = QtGui.QColorSpace.fromIccProfile(QtCore.QByteArray(bytes(icc)))
        if space.isValid() and space.colorModel() == QtGui.QColorSpace.ColorModel.Rgb:
            transform = space.transformationToColorSpace(QtGui.QColorSpace(QtGui.QColorSpace.NamedColorSpace.SRgb))
            image = QtGui.QImage(probe.data, probe.shape[1], 1, probe.shape[1] * 3,
                                 QtGui.QImage.Format.Format_RGB888).convertToFormat(QtGui.QImage.Format.Format_RGB32)
            image.applyColorTransform(transform)
            got = np.frombuffer(image.constBits(), np.uint8, probe.shape[1] * 4).reshape(-1, 4)[:, 2::-1]
            if np.abs(got.astype(np.int16) - want[0]).max() <= _SRGB_AGREE:
                return cls("qt", name, transform=transform)
        # Every colour there is, through LittleCMS once: 67 MB, a third of a second.
        side = np.arange(256, dtype=np.uint8)
        cube = np.empty((256, 256, 256, 3), np.uint8)
        cube[..., 0], cube[..., 1], cube[..., 2] = side[:, None, None], side[None, :, None], side[None, None, :]
        out = cls._littlecms(icc, cube.reshape(4096, 4096, 3), "RGB").reshape(-1, 3)
        table = np.full(1 << 24, 0xFF000000, np.uint32)
        table |= out[:, 0].astype(np.uint32) << 16
        table |= out[:, 1].astype(np.uint32) << 8
        table |= out[:, 2]
        return cls("table", name, table=table)

    @staticmethod
    def _littlecms(icc, pixels, mode):
        """Pixels (rows, columns, 3), or (rows, columns) of greys for mode "L",
        from the profile to sRGB the way export does it. Returns (rows, columns, 3)."""
        import io
        cms = im.ImageCms
        transform = cms.buildTransform(cms.ImageCmsProfile(io.BytesIO(bytes(icc))), cms.createProfile("sRGB"),
                                       mode, "RGB", cms.Intent.RELATIVE_COLORIMETRIC)
        return im.np.asarray(cms.applyTransform(im.Image.fromarray(pixels), transform))

    def apply(self, image):
        """Convert a QImage (Format_RGB32) in place."""
        if self.means == "qt":
            image.applyColorTransform(self.transform)
        else:
            _through_table(image, self.table, 0xFF if self.means == "greys" else 0xFFFFFF)

    def pixel(self, r, g, b):
        """One colour as it is shown."""
        one = QtGui.QImage(1, 1, QtGui.QImage.Format.Format_RGB32)
        one.setPixel(0, 0, QtGui.qRgb(r, g, b))
        self.apply(one)
        shown = one.pixel(0, 0)
        return QtGui.qRed(shown), QtGui.qGreen(shown), QtGui.qBlue(shown)


def _fmt_num(value):
    return f"{value:g}"


def _fmt_angle(angle):
    value = round(angle, 2)
    return f"{value if value != 0 else 0.0:g}"


def _fmt_bytes(n):
    return f"{n / 1024**3:.2f} GB" if n >= 1024**3 else f"{n / 1024**2:,.1f} MB"


# ---------------------------------------------------------------------------
# The picture
# ---------------------------------------------------------------------------

class Canvas(QtWidgets.QWidget):
    """Shows the image with zoom and pan, and the crop box when the tool is on.

    `zoom` is screen (device) pixels per image pixel, so 1.0 is true 100%.
    (cx, cy) is the image point at the middle of the view.
    """

    boxChanged = QtCore.Signal()
    viewChanged = QtCore.Signal()
    hovered = QtCore.Signal(float, float)

    def __init__(self, parent=None):
        super().__init__(parent)
        self.store = None
        self.preview = None      # small cached QImage, shown until the pixels arrive
        self.waiting = None      # cached preview of an image whose file is still being opened
        self.colour = None       # ScreenColour when the picture's numbers aren't sRGB, else None
        self._buffer = None      # the screenful last converted (see _draw_converted)
        self.zoom = 1.0
        self.cx = self.cy = 0.0
        self.fitted = True
        self.box = None          # imaging.CropBox while the crop tool is on
        self.thirds = False
        self.safe = None         # (fu, fv) of the trim-safe line in box units, or None
        self.locked = False      # an export is running: the box can't be changed
        self.drag = None
        self.handle = None
        self.setMouseTracking(True)
        self.setFocusPolicy(Qt.FocusPolicy.StrongFocus)
        self.setAttribute(Qt.WidgetAttribute.WA_OpaquePaintEvent)
        self.setMinimumSize(320, 240)

    # -- view ----------------------------------------------------------------

    def show_waiting(self, preview):
        """Show the cached preview of an image whose file is still being opened
        (None to stop). It is laid out where the picture itself will go."""
        self.waiting = preview
        self.update()

    def set_store(self, store, preview, colour=None):
        self.store, self.preview, self.colour = store, preview, colour
        self.waiting = self._buffer = None
        self.box = None
        self.drag = None
        self.fit_view()

    def _zl(self):
        """Logical (widget) pixels per image pixel."""
        return self.zoom / self.devicePixelRatioF()

    def to_widget(self, x, y):
        zl = self._zl()
        return (x - self.cx) * zl + self.width() / 2, (y - self.cy) * zl + self.height() / 2

    def to_image(self, px, py):
        zl = self._zl()
        return (px - self.width() / 2) / zl + self.cx, (py - self.height() / 2) / zl + self.cy

    def fit_zoom(self):
        if not self.store:
            return 1.0
        dpr, pad = self.devicePixelRatioF(), 10
        z = min((self.width() - 2 * pad) * dpr / self.store.width,
                (self.height() - 2 * pad) * dpr / self.store.height)
        return max(1e-4, min(z, 1.0))  # a small picture is shown at 100%, not blown up

    def fit_view(self):
        if self.store:
            self.zoom = self.fit_zoom()
            self.cx, self.cy = self.store.width / 2, self.store.height / 2
        self.fitted = True
        self.viewChanged.emit()
        self.update()

    def set_zoom(self, zoom, at=None):
        """Zoom, keeping the image point under widget position `at` where it is."""
        if not self.store:
            return
        zoom = max(min(self.fit_zoom() * 0.5, 0.05), min(MAX_ZOOM, zoom))
        ax, ay = at if at else (self.width() / 2, self.height() / 2)
        ix, iy = self.to_image(ax, ay)
        self.zoom = zoom
        zl = self._zl()
        self.cx = ix - (ax - self.width() / 2) / zl
        self.cy = iy - (ay - self.height() / 2) / zl
        self.fitted = False
        self._clamp()
        self.viewChanged.emit()
        self.update()

    def pan_by(self, dx, dy):
        """Move the view by (dx, dy) widget pixels."""
        zl = self._zl()
        self.cx += dx / zl
        self.cy += dy / zl
        self.fitted = False
        self._clamp()
        self.update()

    def _clamp(self):
        if not self.store:
            return
        zl = self._zl()
        slack = 40 / zl
        for attr, size, span in (("cx", self.store.width, self.width()),
                                 ("cy", self.store.height, self.height())):
            half = span / 2 / zl
            if size * zl <= span:
                setattr(self, attr, size / 2)
            else:
                setattr(self, attr, min(max(getattr(self, attr), half - slack), size - half + slack))

    def resizeEvent(self, event):
        if self.fitted:
            self.fit_view()
        else:
            self._clamp()

    # -- painting ------------------------------------------------------------

    def _paint_waiting(self, p):
        # The preview has the picture's shape, so fitting it to the view puts it
        # exactly where the fitted picture will appear.
        image = self.waiting
        w, h = image.width(), image.height()
        pad = 10
        scale = min((self.width() - 2 * pad) / w, (self.height() - 2 * pad) / h)
        if max(w, h) < previews.PREVIEW_MAX:
            # A picture this small is its own preview, and is shown at 100% at most.
            scale = min(scale, 1 / self.devicePixelRatioF())
        p.setRenderHint(QtGui.QPainter.RenderHint.SmoothPixmapTransform, True)
        p.drawImage(QRectF((self.width() - w * scale) / 2, (self.height() - h * scale) / 2,
                           w * scale, h * scale), image)

    def paintEvent(self, event):
        p = QtGui.QPainter(self)
        p.fillRect(self.rect(), QtGui.QColor(16, 16, 18))
        if self.waiting is not None:
            self._paint_waiting(p)
            return
        if not self.store:
            p.setPen(QtGui.QColor(120, 120, 128))
            p.drawText(self.rect(), Qt.AlignmentFlag.AlignCenter,
                       "Open an image (Ctrl+O), or drop one here")
            return
        self._paint_image(p)
        if self.box:
            self._paint_box(p)
        else:
            self.handle = None

    def _paint_image(self, p):
        s = self.store
        zl = self._zl()
        smooth = QtGui.QPainter.RenderHint.SmoothPixmapTransform
        x0, y0 = self.to_image(0, 0)
        x1, y1 = self.to_image(self.width(), self.height())
        x0, y0, x1, y1 = max(0.0, x0), max(0.0, y0), min(s.width, x1), min(s.height, y1)
        if x1 <= x0 or y1 <= y0:
            return
        loaded = s.done.is_set() and s.error is None
        if not loaded and self.preview is not None:
            p.setRenderHint(smooth, True)
            tx, ty = self.to_widget(0, 0)
            p.drawImage(QRectF(tx, ty, s.width * zl, s.height * zl), self.preview)

        k = s.level_for(self.zoom)
        level = s.levels[k]
        f = 1 << k
        hk, wk = level.shape[:2]
        lx0, ly0 = int(x0 // f), int(y0 // f)
        lx1, ly1 = min(wk, math.ceil(x1 / f)), min(hk, math.ceil(y1 / f))
        if lx1 <= lx0 or ly1 <= ly0:
            return
        # Blend when shrinking or mildly enlarging; show hard pixels when well zoomed in.
        p.setRenderHint(smooth, self.zoom * f < 3)
        flat = level.reshape(-1)
        stride, cols = wk * 3, lx1 - lx0
        for r0, r1 in s.ready_runs(k, ly0, ly1):
            # Wrap the rows where they sit in memory: no copy.
            start = (r0 * wk + lx0) * 3
            rows = flat[start:start + (r1 - r0 - 1) * stride + cols * 3]
            image = QtGui.QImage(rows.data, cols, r1 - r0, stride,
                                 QtGui.QImage.Format.Format_RGB888)
            tx, ty = self.to_widget(lx0 * f, r0 * f)
            target = QRectF(tx, ty, cols * f * zl, (r1 - r0) * f * zl)
            if self.colour is None:
                p.drawImage(target, image)
            else:
                self._draw_converted(p, image, target)

    def _draw_converted(self, p, image, target):
        """Draw rows of a picture whose numbers are not sRGB (see ScreenColour).

        They are scaled into a buffer of screen pixels first, and the buffer is
        converted: one screenful at the most, however many pixels of the
        picture are behind it. (Converted after scaling, as a save does it:
        the picture's own numbers are what gets averaged.)"""
        dpr = self.devicePixelRatioF()
        left, top = target.left() * dpr, target.top() * dpr
        right, bottom = target.right() * dpr, target.bottom() * dpr
        # The screen pixels Qt would fill drawing straight to the window (those
        # whose edges round into the rectangle), kept to the ones in view.
        x0, y0 = max(0, math.floor(left + 0.5)), max(0, math.floor(top + 0.5))
        x1 = min(math.ceil(self.width() * dpr), math.floor(right + 0.5))
        y1 = min(math.ceil(self.height() * dpr), math.floor(bottom + 0.5))
        if x1 <= x0 or y1 <= y0:
            return
        smooth = QtGui.QPainter.RenderHint.SmoothPixmapTransform
        blend = p.testRenderHint(smooth)
        # Picture pixels to a screen pixel, to find the part of the picture those are.
        sx, sy = image.width() / (right - left), image.height() / (bottom - top)
        # The buffer is kept from frame to frame: a new one of a 3840 x 2160
        # screenful costs 2 ms each time, which is a third of this whole detour.
        buffer = self._buffer
        if buffer is None or (buffer.width(), buffer.height()) != (x1 - x0, y1 - y0):
            buffer = self._buffer = QtGui.QImage(x1 - x0, y1 - y0, QtGui.QImage.Format.Format_RGB32)
        buffer.setDevicePixelRatio(1)
        painter = QtGui.QPainter(buffer)
        painter.setRenderHint(smooth, blend)
        painter.drawImage(QRectF(0, 0, x1 - x0, y1 - y0), image,
                          QRectF((x0 - left) * sx, (y0 - top) * sy, (x1 - x0) * sx, (y1 - y0) * sy))
        painter.end()
        self.colour.apply(buffer)
        buffer.setDevicePixelRatio(dpr)
        p.setRenderHint(smooth, False)      # the buffer goes to the window pixel for pixel
        p.drawImage(QPointF(x0 / dpr, y0 / dpr), buffer)
        p.setRenderHint(smooth, blend)

    def _box_point(self, fu, fv):
        return QPointF(*self.to_widget(*self.box.point(fu, fv)))

    def _paint_box(self, p):
        b = self.box
        p.setRenderHint(QtGui.QPainter.RenderHint.Antialiasing, True)
        corners = [self._box_point(fu, fv) for _, fu, fv in b.CORNERS]
        outline = QtGui.QPolygonF(corners)

        shade = QtGui.QPainterPath()
        shade.setFillRule(Qt.FillRule.OddEvenFill)
        shade.addRect(QRectF(self.rect()))
        shade.addPolygon(outline)
        shade.closeSubpath()
        p.fillPath(shade, QtGui.QColor(0, 0, 0, 170))

        p.setBrush(Qt.BrushStyle.NoBrush)
        if self.thirds:
            p.setPen(QtGui.QPen(QtGui.QColor(255, 255, 255, 110), 1))
            for f in (-1 / 3, 1 / 3):
                p.drawLine(self._box_point(f, -1), self._box_point(f, 1))
                p.drawLine(self._box_point(-1, f), self._box_point(1, f))
        if self.safe:
            fu, fv = self.safe
            margin = b.w * self._zl() * (1 - fu) / 2
            if margin >= 2 and fu > 0 and fv > 0:
                pen = QtGui.QPen(QtGui.QColor("#ffd166"), 1, Qt.PenStyle.DashLine)
                p.setPen(pen)
                p.drawPolygon(QtGui.QPolygonF([self._box_point(sx * fu, sy * fv)
                                               for _, sx, sy in b.CORNERS]))
        p.setPen(QtGui.QPen(QtGui.QColor(255, 255, 255), 1.5))
        p.drawPolygon(outline)

        # Turn handle: on a stalk out from the top edge, or just inside it when
        # there's no room above (a full-height box at the top of the view).
        (_, _), (vx, vy) = b.axes()
        top = self._box_point(0, -1)
        stalk, radius = 28.0, 7.0
        hx, hy = top.x() - vx * stalk, top.y() - vy * stalk
        if not (radius <= hx <= self.width() - radius and radius <= hy <= self.height() - radius):
            inside = min(stalk, b.h * self._zl() * 0.3)
            hx, hy = top.x() + vx * inside, top.y() + vy * inside
        p.drawLine(top, QPointF(hx, hy))
        p.setPen(QtGui.QPen(QtGui.QColor(0, 0, 0), 1))
        p.setBrush(QtGui.QColor(255, 255, 255))
        p.drawEllipse(QPointF(hx, hy), radius, radius)
        for c in corners:
            p.drawRect(QRectF(c.x() - 4, c.y() - 4, 8, 8))
        self.handle = (hx, hy)

    # -- mouse ---------------------------------------------------------------

    def hit(self, x, y):
        """What a widget position is over: 'rotate', a corner name, 'move', or None."""
        if not self.box or self.locked:
            return None
        if self.handle and math.dist((x, y), self.handle) <= 12:
            return "rotate"
        for name, fu, fv in self.box.CORNERS:
            if math.dist((x, y), self.to_widget(*self.box.point(fu, fv))) <= 10:
                return name
        if self.box.contains(*self.to_image(x, y)):
            return "move"
        return None

    def press(self, x, y, left=True):
        """Start a drag at widget position (x, y)."""
        what = self.hit(x, y) if left else None
        ix, iy = self.to_image(x, y)
        b = self.box
        if what == "move":
            self.drag = ("move", ix - b.cx, iy - b.cy)
        elif what == "rotate":
            self.drag = ("rotate", b.cx, b.cy, b.w)
        elif what:
            fu, fv = next((u, v) for n, u, v in b.CORNERS if n == what)
            self.drag = ("size", b.point(-fu, -fv), fu, fv)
        else:
            self.drag = ("pan", x, y)
            self.setCursor(Qt.CursorShape.ClosedHandCursor)

    def move(self, x, y, shift=False):
        """Pointer moved to widget position (x, y)."""
        ix, iy = self.to_image(x, y)
        self.hovered.emit(ix, iy)
        if not self.drag:
            self._hover_cursor(x, y)
            return
        kind = self.drag[0]
        b = self.box
        if kind == "pan":
            _, px, py = self.drag
            self.drag = ("pan", x, y)
            self.pan_by(px - x, py - y)
            return
        if b is None or self.locked:
            # The box was taken away mid-drag (C or Esc with the button held),
            # or a save has fixed it: the drag ends there.
            self.release()
            self._hover_cursor(x, y)
            return
        if kind == "move":
            b.place(ix - self.drag[1], iy - self.drag[2], b.w)
        elif kind == "rotate":
            _, cx, cy, w = self.drag
            angle = math.degrees(math.atan2(iy - cy, ix - cx)) + 90
            angle = round(angle / 15) * 15 if shift else round(angle, 1)
            b.set_angle(angle, keep=(cx, cy, w))
        else:
            _, anchor, fu, fv = self.drag
            b.drag_corner(anchor, fu, fv, ix, iy)
        self.boxChanged.emit()
        self.update()

    def release(self):
        self.drag = None
        self.unsetCursor()

    def wheel(self, x, y, delta, shift=False, ctrl=False):
        if self.box and not self.locked and (shift or ctrl):
            b = self.box
            if ctrl:
                b.set_angle(round(b.angle + (0.5 if delta > 0 else -0.5), 2))
            else:
                b.place(b.cx, b.cy, b.w * (0.95 if delta > 0 else 1 / 0.95))
            self.boxChanged.emit()
            self.update()
        else:
            self.set_zoom(self.zoom * 1.25 ** (delta / 120), (x, y))

    def double_click(self, x, y):
        if self.hit(x, y):
            return
        if self.zoom < 0.999:
            self.set_zoom(1.0, (x, y))
        else:
            self.fit_view()

    def _hover_cursor(self, x, y):
        what = self.hit(x, y)
        shape = Qt.CursorShape
        if what in ("nw", "se", "ne", "sw"):
            if im.is_level(self.box.angle):
                cursor = shape.SizeFDiagCursor if what in ("nw", "se") else shape.SizeBDiagCursor
            else:
                cursor = shape.CrossCursor
        else:
            cursor = {"rotate": shape.PointingHandCursor, "move": shape.SizeAllCursor}.get(
                what, shape.ArrowCursor)
        self.setCursor(cursor)

    def mousePressEvent(self, event):
        self.setFocus()
        if self.store:
            pos = event.position()
            self.press(pos.x(), pos.y(), event.button() == Qt.MouseButton.LeftButton)

    def mouseMoveEvent(self, event):
        if self.store:
            pos = event.position()
            self.move(pos.x(), pos.y(),
                      bool(event.modifiers() & Qt.KeyboardModifier.ShiftModifier))

    def mouseReleaseEvent(self, event):
        self.release()

    def mouseDoubleClickEvent(self, event):
        if self.store and event.button() == Qt.MouseButton.LeftButton:
            pos = event.position()
            self.double_click(pos.x(), pos.y())

    def wheelEvent(self, event):
        if not self.store:
            return
        delta = event.angleDelta().y() or event.angleDelta().x()
        if delta:
            pos, mods = event.position(), event.modifiers()
            self.wheel(pos.x(), pos.y(), delta,
                       bool(mods & Qt.KeyboardModifier.ShiftModifier),
                       bool(mods & Qt.KeyboardModifier.ControlModifier))

    def keyPressEvent(self, event):
        moves = {Qt.Key.Key_Left: (-1, 0), Qt.Key.Key_Right: (1, 0),
                 Qt.Key.Key_Up: (0, -1), Qt.Key.Key_Down: (0, 1)}
        turns = {Qt.Key.Key_BracketLeft: -0.1, Qt.Key.Key_BracketRight: 0.1,
                 Qt.Key.Key_BraceLeft: -1.0, Qt.Key.Key_BraceRight: 1.0}
        key = event.key()
        shift = bool(event.modifiers() & Qt.KeyboardModifier.ShiftModifier)
        if key in moves and self.store:
            dx, dy = moves[key]
            if self.box and not self.locked:
                step = (10 if shift else 1) / self._zl()  # screen pixels, in image px
                b = self.box
                b.place(b.cx + dx * step, b.cy + dy * step, b.w)
                self.boxChanged.emit()
                self.update()
            else:
                step = self.width() * (0.5 if shift else 0.1)
                self.pan_by(dx * step, dy * step)
        elif key in turns and self.box and not self.locked:
            self.box.set_angle(round(self.box.angle + turns[key], 2))
            self.boxChanged.emit()
            self.update()
        else:
            super().keyPressEvent(event)


# ---------------------------------------------------------------------------
# The window
# ---------------------------------------------------------------------------

class SaveOptions(QtWidgets.QDialog):
    """Quality and lossless choice for a lossy format, asked by Save as."""

    def __init__(self, parent, spec, quality, lossless, summary):
        super().__init__(parent)
        self.setWindowTitle(f"Save as {spec.label.split(' (')[0]}")
        layout = QtWidgets.QVBoxLayout(self)
        layout.addWidget(QtWidgets.QLabel(summary))
        line = QtWidgets.QHBoxLayout()
        line.addWidget(QtWidgets.QLabel("Quality"))
        self.slider = QtWidgets.QSlider(Qt.Orientation.Horizontal)
        self.slider.setRange(1, 100)
        self.spin = QtWidgets.QSpinBox()
        self.spin.setRange(1, 100)
        self.slider.valueChanged.connect(self.spin.setValue)
        self.spin.valueChanged.connect(self.slider.setValue)
        self.spin.setValue(quality)
        line.addWidget(self.slider, 1)
        line.addWidget(self.spin)
        layout.addLayout(line)
        self.lossless = QtWidgets.QCheckBox("Lossless (every pixel exact, bigger file)")
        self.lossless.setVisible(spec.lossless)
        self.lossless.toggled.connect(lambda on: (self.slider.setEnabled(not on),
                                                  self.spin.setEnabled(not on)))
        self.lossless.setChecked(bool(lossless and spec.lossless))
        layout.addWidget(self.lossless)
        if spec.note:
            note = QtWidgets.QLabel(spec.note)
            note.setWordWrap(True)
            note.setStyleSheet("color: #9a9aa2;")
            layout.addWidget(note)
        buttons = QtWidgets.QDialogButtonBox(QtWidgets.QDialogButtonBox.StandardButton.Save
                                             | QtWidgets.QDialogButtonBox.StandardButton.Cancel)
        buttons.accepted.connect(self.accept)
        buttons.rejected.connect(self.reject)
        layout.addWidget(buttons)
        self.setMinimumWidth(380)

    def values(self):
        return self.spin.value(), self.lossless.isChecked()


class StatusText(QtWidgets.QLabel):
    """A line of the status bar that is cut short with "…" when there isn't
    room for it, instead of holding the window wide open. The whole text is
    in its tooltip."""

    def setText(self, text):
        super().setText(text)
        self.setToolTip(text)
        self.updateGeometry()

    def minimumSizeHint(self):
        return QtCore.QSize(40, super().minimumSizeHint().height())

    def paintEvent(self, event):
        p = QtGui.QPainter(self)
        p.setPen(self.palette().color(self.foregroundRole()))
        text = self.fontMetrics().elidedText(self.text(), Qt.TextElideMode.ElideRight, self.width())
        p.drawText(self.rect(), int(Qt.AlignmentFlag.AlignLeft | Qt.AlignmentFlag.AlignVCenter), text)


class Main(QtWidgets.QMainWindow):
    arrived = QtCore.Signal()      # a background thread has put something in the inbox
    load_ended = QtCore.Signal()   # the last pixels of the image are in

    def __init__(self, initial=None):
        super().__init__()
        self.setWindowTitle(APP_NAME)
        self.setAcceptDrops(True)
        self.store = None
        self.pending_path = None  # an image being opened that isn't on screen yet
        self.paging_from = None   # the last picture asked for, opened or not: where PgUp / PgDn step from
        self.open_token = 0
        # One picture is opened at a time, by one opener thread, and only the newest
        # one asked for: see open_path and _open_next.
        self._open_lock = threading.Lock()
        self._wanted = None           # (token, path) asked for and not yet being opened
        self._opening = False         # the opener thread is running
        self._taken = threading.Event()   # the window has taken the store the opener last sent
        self._retiring = []           # stores told to stop whose loads may still be running
        self.save_thread = None       # the thread writing a file, while busy
        self.save_part = None         # the unfinished file it writes to (removed if it is left behind)
        self.close_after_save = False  # the window was closed during a save: it goes when that ends
        self.loading = False
        self.opened_at = 0.0
        self.seen_version = -1
        self.busy = False
        self.saving = None        # the SaveFormat being written, while busy
        self.loaded_note = ""
        self.cancel = threading.Event()
        self.events = queue.Queue()
        self.inbox = queue.Queue()   # (token, path, "store" | "preview", result) from background threads
        self.pending_preview = None  # cached preview of the image being opened, once it has been read
        self.dock = None             # the crop panel: built the first time it is wanted
        self.up = False              # the window has been shown
        self.last_export = None
        self.settings = QtCore.QSettings("DeepFieldViewer", "Viewer")

        self.canvas = Canvas()
        self.setCentralWidget(self.canvas)
        self._build_toolbar()
        self._build_status()
        self.canvas.boxChanged.connect(self.on_box_changed)
        self.canvas.viewChanged.connect(self.update_zoom_label)
        self.canvas.hovered.connect(self.on_hover)
        self.arrived.connect(self._take)
        self.load_ended.connect(self.tick)

        geometry = self.settings.value("geometry")
        if geometry is None or not self.restoreGeometry(geometry):
            area = self.screen().availableGeometry()
            self.resize(int(area.width() * 0.85), int(area.height() * 0.85))
            self.move(area.center() - self.rect().center())

        self.timer = QtCore.QTimer(self)
        self.timer.timeout.connect(self.tick)
        self.timer.start(30)
        if initial:
            # Now, not once the window is up: the file is opened and read on
            # other threads while Windows creates the window.
            self.open_path(initial)

    # -- layout --------------------------------------------------------------

    def _build_toolbar(self):
        bar = self.toolbar = self.addToolBar("Main")
        bar.setMovable(False)
        bar.setToolButtonStyle(Qt.ToolButtonStyle.ToolButtonTextOnly)

        def action(text, slot, *keys, tip=None, checkable=False):
            act = QtGui.QAction(text, self)
            act.setShortcuts([QtGui.QKeySequence(k) for k in keys])
            act.setToolTip(f"{tip or text} ({', '.join(keys)})" if keys else (tip or text))
            act.setCheckable(checkable)
            act.triggered.connect(slot)
            bar.addAction(act)
            self.addAction(act)  # so the key still works with the toolbar hidden (full screen)
            return act

        action("Open…", self.choose_image, "Ctrl+O", tip="Open an image")
        action("Save as…", self.save_as, "Ctrl+S",
               tip="Save the whole image in another format")
        action("◀", lambda: self.open_neighbour(-1), "PgUp", tip="Previous image in the folder")
        action("▶", lambda: self.open_neighbour(1), "PgDown", tip="Next image in the folder")
        bar.addSeparator()
        action("Fit", self.canvas.fit_view, "F", "0", tip="Fit the whole image in the window")
        action("100%", lambda: self.canvas.set_zoom(1.0), "1", tip="One image pixel per screen pixel")
        action("−", lambda: self.canvas.set_zoom(self.canvas.zoom / 1.5), "-", tip="Zoom out")
        action("+", lambda: self.canvas.set_zoom(self.canvas.zoom * 1.5), "+", "=", tip="Zoom in")
        bar.addSeparator()
        self.crop_action = action("Crop / export", self.toggle_crop, "C",
                                  tip="Show or hide the crop tool", checkable=True)
        action("Full screen", self.toggle_fullscreen, "F11", tip="Full screen")
        leave = QtGui.QAction(self)
        leave.setShortcut(QtGui.QKeySequence("Esc"))
        leave.triggered.connect(self.on_escape)
        self.addAction(leave)

    def _build_status(self):
        bar = self.statusBar()
        # What is wrong with the file on screen (ImageStore.warning), first in the
        # line and in amber: it stays there whatever else the line is saying.
        self.warn_label = StatusText("")
        look = self.warn_label.palette()
        look.setColor(QtGui.QPalette.ColorRole.WindowText, QtGui.QColor(AMBER))
        self.warn_label.setPalette(look)
        self.warn_label.hide()
        bar.addWidget(self.warn_label)
        self.msg = StatusText(VIEW_HINT)
        bar.addWidget(self.msg, 1)
        self.load_bar = QtWidgets.QProgressBar()
        self.load_bar.setRange(0, 100)
        self.load_bar.setFixedWidth(140)
        self.load_bar.setTextVisible(False)
        self.load_bar.hide()
        self.pixel_label = QtWidgets.QLabel("")
        self.zoom_label = QtWidgets.QLabel("")
        for widget in (self.load_bar, self.pixel_label, self.zoom_label):
            bar.addPermanentWidget(widget)

    def engine(self):
        """The image engine, or None (after saying so) if it can't be loaded."""
        try:
            return ENGINE.get()
        except Exception as exc:
            QtWidgets.QMessageBox.critical(self, APP_NAME, plain_words(exc, "start"))
            return None

    def _panel(self):
        """Build the crop panel if it isn't there yet: it is the slowest part of
        the window to build and it needs the engine, and neither starting nor
        looking at an image needs it. False if it can't be built."""
        if self.dock is None:
            if self.engine() is None:
                return False
            self._build_panel()
            self._describe_image()
        return True

    def _describe_image(self):
        s = self.store
        if s is None or self.dock is None:
            return
        depth = "" if s.bits <= 8 else f", {s.bits}-bit (shown and saved as 8-bit)"
        colour = s.profile or "no colour profile"
        if self.canvas.colour is not None:
            colour += " (shown as sRGB)"
        self.file_label.setText(f"{os.path.basename(s.path)}\n{s.width:,} × {s.height:,} px{depth}\n{colour}")

    def _build_panel(self):
        dock = self.dock = QtWidgets.QDockWidget("Crop and export", self)
        dock.setFeatures(QtWidgets.QDockWidget.DockWidgetFeature.NoDockWidgetFeatures)
        dock.setTitleBarWidget(QtWidgets.QWidget())
        scroll = QtWidgets.QScrollArea()
        scroll.setWidgetResizable(True)
        scroll.setFrameShape(QtWidgets.QFrame.Shape.NoFrame)
        scroll.setHorizontalScrollBarPolicy(Qt.ScrollBarPolicy.ScrollBarAlwaysOff)
        panel = QtWidgets.QWidget()
        outer = QtWidgets.QVBoxLayout(panel)
        outer.setContentsMargins(10, 10, 10, 10)
        outer.setSpacing(8)
        scroll.setWidget(panel)
        dock.setWidget(scroll)
        self.addDockWidget(Qt.DockWidgetArea.RightDockWidgetArea, dock)
        dock.hide()

        def group(title):
            box = QtWidgets.QGroupBox(title)
            layout = QtWidgets.QVBoxLayout(box)
            layout.setSpacing(6)
            outer.addWidget(box)
            return layout

        def row(layout, *widgets, stretch_last=False):
            line = QtWidgets.QHBoxLayout()
            for i, w in enumerate(widgets):
                if w is None:
                    line.addStretch(1)
                elif isinstance(w, str):
                    line.addWidget(QtWidgets.QLabel(w))
                else:
                    line.addWidget(w, 1 if stretch_last and i == len(widgets) - 1 else 0)
            layout.addLayout(line)
            return line

        def wrapped():
            label = QtWidgets.QLabel("")
            label.setWordWrap(True)
            return label

        # Image
        g = group("Image")
        self.file_label = wrapped()
        self.file_label.setText("No image open")
        g.addWidget(self.file_label)

        # Output size: a print (inches at a PPI) or a screen (pixels)
        g = group("Output size")
        self.rb_print = QtWidgets.QRadioButton("Print")
        self.rb_screen = QtWidgets.QRadioButton("Screen / wallpaper")
        self.rb_print.setChecked(True)
        row(g, self.rb_print, self.rb_screen, None)
        self.rb_print.toggled.connect(self.on_mode)
        self.pages = QtWidgets.QStackedWidget()
        g.addWidget(self.pages)

        page = QtWidgets.QWidget()
        lay = QtWidgets.QVBoxLayout(page)
        lay.setContentsMargins(0, 0, 0, 0)
        self.size_box = QtWidgets.QComboBox()
        self.size_box.addItems(SIZES + ["Custom"])
        self.size_box.setCurrentText("24 x 36")
        self.size_box.activated.connect(self.on_size_preset)
        swap = QtWidgets.QPushButton("Swap W/H")
        swap.clicked.connect(self.swap_orientation)
        row(lay, "Size", self.size_box, None, swap)
        self.w_edit, self.h_edit = QtWidgets.QLineEdit("36"), QtWidgets.QLineEdit("24")
        for edit in (self.w_edit, self.h_edit):
            edit.setFixedWidth(64)
            edit.editingFinished.connect(self.on_size_typed)
        row(lay, "Width", self.w_edit, "Height", self.h_edit, "in", None)
        self.ppi_box = QtWidgets.QComboBox()
        self.ppi_box.setEditable(True)
        self.ppi_box.addItems(PPI_CHOICES)
        self.ppi_box.setCurrentText("300")
        self.ppi_box.setInsertPolicy(QtWidgets.QComboBox.InsertPolicy.NoInsert)
        self.ppi_box.currentTextChanged.connect(lambda _: self.update_readout())
        row(lay, "PPI", self.ppi_box, stretch_last=True)
        self.pages.addWidget(page)

        page = QtWidgets.QWidget()
        lay = QtWidgets.QVBoxLayout(page)
        lay.setContentsMargins(0, 0, 0, 0)
        self.screen_labels = [f"{r}  ({n})" for r, n in SCREENS]
        self.screen_box = QtWidgets.QComboBox()
        self.screen_box.addItems(self.screen_labels + ["Custom"])
        self.screen_box.activated.connect(self.on_screen_preset)
        swap = QtWidgets.QPushButton("Swap W/H")
        swap.clicked.connect(self.swap_orientation)
        row(lay, "Screen", self.screen_box, None, swap)
        self.sw_edit, self.sh_edit = QtWidgets.QLineEdit("1920"), QtWidgets.QLineEdit("1080")
        for edit in (self.sw_edit, self.sh_edit):
            edit.setFixedWidth(64)
            edit.editingFinished.connect(self.on_screen_typed)
        row(lay, "Width", self.sw_edit, "Height", self.sh_edit, "px", None)
        lay.addStretch(1)
        self.pages.addWidget(page)

        self.res_label, self.res_note = wrapped(), wrapped()
        g.addWidget(self.res_label)
        g.addWidget(self.res_note)

        # Crop
        g = group("Crop")
        largest = QtWidgets.QPushButton("Largest")
        largest.clicked.connect(lambda: self.with_box(lambda b: b.largest()))
        centre = QtWidgets.QPushButton("Center")
        centre.clicked.connect(lambda: self.with_box(lambda b: b.centre()))
        line = row(g, largest, centre)
        line.setStretch(0, 1)
        line.setStretch(1, 1)
        self.angle_spin = QtWidgets.QDoubleSpinBox()
        self.angle_spin.setRange(-180, 180)
        self.angle_spin.setDecimals(2)
        self.angle_spin.setSingleStep(0.5)
        self.angle_spin.setWrapping(True)
        self.angle_spin.setKeyboardTracking(False)
        self.angle_spin.setSuffix("°")
        self.angle_spin.valueChanged.connect(
            lambda v: self.with_box(lambda b: b.set_angle(v)))
        level = QtWidgets.QPushButton("Level")
        level.clicked.connect(lambda: self.with_box(lambda b: b.set_angle(0)))
        row(g, "Angle", self.angle_spin, "(+ = clockwise)", None, level)
        self.thirds_check = QtWidgets.QCheckBox("Thirds grid")
        self.safe_check = QtWidgets.QCheckBox('Trim-safe line (¼")')
        self.safe_check.setChecked(True)
        self.thirds_check.toggled.connect(lambda _: self.sync_overlay())
        self.safe_check.toggled.connect(lambda _: self.sync_overlay())
        row(g, self.thirds_check, self.safe_check, None)
        self.crop_label = wrapped()
        g.addWidget(self.crop_label)

        # Output file
        g = group("Output file")
        self.fmt_box = QtWidgets.QComboBox()
        self.fmt_box.setMaxVisibleItems(24)
        for spec in im.formats.SAVE.values():
            self.fmt_box.addItem(spec.label, spec.key)
        row(g, "Format", self.fmt_box, stretch_last=True)
        self.q_label = QtWidgets.QLabel("Quality")
        self.q_spin = QtWidgets.QSpinBox()
        self.q_spin.setRange(1, 100)
        self.lossless_check = QtWidgets.QCheckBox("Lossless")
        row(g, self.q_label, self.q_spin, self.lossless_check, None)
        self.fmt_note = wrapped()
        self.fmt_note.setStyleSheet("color: #9a9aa2;")
        g.addWidget(self.fmt_note)
        # Each format remembers its own quality.
        self.quality = {k: int(self.settings.value(f"quality/{k}", f.quality or 90))
                        for k, f in im.formats.SAVE.items()}
        self.lossless = {k: self.settings.value(f"lossless/{k}", "false") == "true"
                         for k in im.formats.SAVE}
        saved = self.fmt_box.findData(self.settings.value("format", "jpeg"))
        self.fmt_box.setCurrentIndex(max(0, saved))
        self.fmt_box.currentIndexChanged.connect(lambda _: self.on_format())
        self.q_spin.valueChanged.connect(self.on_quality)
        self.lossless_check.toggled.connect(self.on_quality)
        self.on_format()
        self.colour_box = QtWidgets.QComboBox()
        self.colour_box.addItems(COLOUR_MODES)
        row(g, "Colour", self.colour_box, stretch_last=True)
        self.linear_check = QtWidgets.QCheckBox("Linear-light downsampling (brighter stars)")
        g.addWidget(self.linear_check)

        # Export
        g = group("Export")
        self.export_btn = QtWidgets.QPushButton("Export…")
        self.export_btn.setEnabled(False)
        self.export_btn.clicked.connect(self.start_export)
        self.cancel_btn = QtWidgets.QPushButton("Cancel")
        self.cancel_btn.setEnabled(False)
        self.cancel_btn.clicked.connect(self.request_cancel)
        line = row(g, self.export_btn, self.cancel_btn)
        line.setStretch(0, 1)
        self.progress = QtWidgets.QProgressBar()
        self.progress.setRange(0, 100)
        self.progress.setTextVisible(False)
        g.addWidget(self.progress)
        self.view_btn = QtWidgets.QPushButton("Open result")
        self.view_btn.setEnabled(False)
        self.view_btn.clicked.connect(self.open_result)
        self.folder_btn = QtWidgets.QPushButton("Show in folder")
        self.folder_btn.setEnabled(False)
        self.folder_btn.clicked.connect(self.show_result)
        line = row(g, self.view_btn, self.folder_btn)
        line.setStretch(0, 1)
        line.setStretch(1, 1)
        outer.addStretch(1)
        panel.setMinimumWidth(panel.sizeHint().width())
        self._match_screen_label()

    # -- small helpers -------------------------------------------------------

    def say(self, text=None):
        self.msg.setText(text or (CROP_HINT if self.canvas.box else VIEW_HINT))

    def show_warning(self):
        """Keep the status line's warning in step with the image on screen: a
        damaged or incomplete file, a camera RAW shown by its embedded preview
        (ImageStore.warning). In the line rather than in a dialog: the picture
        is there to look at, but nobody should crop and print from it unawares."""
        s = self.store
        text = f"⚠ {os.path.basename(s.path)}: {s.warning}" if s is not None and s.warning else ""
        if text != self.warn_label.text():
            self.warn_label.setText(text)
            self.warn_label.setVisible(bool(text))

    def crop_on(self):
        return self.crop_action.isChecked()

    def fmt(self):
        """The format chosen in the crop panel."""
        return im.formats.SAVE[self.fmt_box.currentData()]

    def on_format(self):
        spec = self.fmt()
        for widget in (self.q_spin, self.lossless_check):
            widget.blockSignals(True)
        self.q_spin.setValue(self.quality[spec.key])
        self.lossless_check.setChecked(self.lossless[spec.key] and spec.lossless)
        for widget in (self.q_spin, self.lossless_check):
            widget.blockSignals(False)
        self.q_label.setVisible(bool(spec.quality))
        self.q_spin.setVisible(bool(spec.quality))
        self.q_spin.setEnabled(not self.lossless_check.isChecked())
        self.lossless_check.setVisible(spec.lossless)
        self.fmt_note.setText(spec.note)
        self.fmt_note.setVisible(bool(spec.note))
        self.settings.setValue("format", spec.key)
        self.update_readout()

    def on_quality(self):
        spec = self.fmt()
        self.remember_quality(spec, self.q_spin.value(), self.lossless_check.isChecked())
        self.q_spin.setEnabled(not self.lossless_check.isChecked())

    def remember_quality(self, spec, quality, lossless):
        self.quality[spec.key], self.lossless[spec.key] = quality, lossless
        self.settings.setValue(f"quality/{spec.key}", quality)
        self.settings.setValue(f"lossless/{spec.key}", "true" if lossless else "false")

    def mode(self):
        return "print" if self.rb_print.isChecked() else "screen"

    def with_box(self, change):
        """Apply a change to the crop box, then refresh everything that shows it."""
        box = self.canvas.box
        if not box or self.busy:
            return
        change(box)
        self.on_box_changed()
        self.canvas.update()

    def update_zoom_label(self):
        self.zoom_label.setText(f"  {self.canvas.zoom * 100:.0f}%  " if self.store else "")

    def on_hover(self, x, y):
        s = self.store
        if not s or not (0 <= x < s.width and 0 <= y < s.height):
            self.pixel_label.setText("")
            return
        xi, yi = int(x), int(y)
        text = f"{xi:,}, {yi:,}"
        if s.full is not None and s.band_done[yi // s.band_h]:
            r, g, b = (int(v) for v in s.full[yi, xi])
            colour = self.canvas.colour
            if colour is None:
                text += f"   RGB {r} {g} {b}"
            else:
                # The colour as it is on the screen (and in a save converted to
                # sRGB), then the number the file itself holds.
                shown = colour.pixel(r, g, b)
                text += "   RGB {} {} {}   (in the file: {} {} {})".format(*shown, r, g, b)
        self.pixel_label.setText(text + "  ")

    # -- opening -------------------------------------------------------------

    def choose_image(self):
        if self.busy or self.engine() is None:
            return
        here = self.pending_path or (self.store.path if self.store else None)
        start = os.path.dirname(here) if here else os.path.expanduser("~\\Documents")
        patterns = " ".join("*" + e for e in im.formats.READ_EXTS)
        path, _ = QtWidgets.QFileDialog.getOpenFileName(
            self, "Open image", start, f"Images ({patterns});;All files (*.*)")
        if path:
            self.open_path(path)

    def open_neighbour(self, step):
        # From the last picture asked for, even when it couldn't be opened, so
        # that the next press moves on past a file that won't open.
        here = self.pending_path or self.paging_from or (self.store.path if self.store else None)
        if not here or self.busy or self.engine() is None:
            return
        target = neighbour(here, step, im.formats.READ_EXTS)
        if target:
            self.open_path(target)

    def open_path(self, path):
        """Start opening an image. The header (and, for formats that can only be
        decoded whole, the pixels) is read on another thread, so the window
        never freezes; the picture arrives in _opened.

        Only the newest picture asked for is opened. A held PgDn asks for
        thirty a second: those asked for while another is being opened are
        skipped, and each is opened only once the loads of the pictures it
        replaces have stopped and let go of their memory (see _open_next)."""
        if self.busy:
            return
        path = os.path.abspath(path)
        self.open_token += 1
        token = self.open_token
        self.pending_path = self.paging_from = path
        self.pending_preview = None
        self.opened_at = time.perf_counter()
        self.say(f"Opening {os.path.basename(path)}…")
        self.load_bar.setRange(0, 0)   # busy
        self.load_bar.show()
        if self.dock is not None:
            self.export_btn.setEnabled(False)
        with self._open_lock:
            self._wanted = (token, path)
            start, self._opening = not self._opening, True
        if start:
            threading.Thread(target=self._open_next, daemon=True, name="opener").start()

        def read_preview():
            # The cached preview of an image seen before. Qt decodes it without
            # holding the interpreter, so this runs truly alongside the rest.
            try:
                cache = previews.preview_cache_path(path)
                if token != self.open_token or not os.path.exists(cache):
                    return      # (another picture has been asked for since)
                preview = QtGui.QImage(cache)
            except Exception:
                return
            if not preview.isNull():
                self._post(token, path, "preview", preview)

        if QtWidgets.QApplication.instance() is not None:
            threading.Thread(target=read_preview, daemon=True).start()

    def _open_next(self):
        """The opener thread: opens the newest picture asked for, then the newest
        asked for since, until there is none."""
        while True:
            with self._open_lock:
                want, self._wanted = self._wanted, None
                if want is None:
                    self._opening = False
                    return
            token, path = want
            # Pictures replaced or skipped are still being read until their loaders
            # notice they have been told to stop (a decoder that takes the file whole
            # can't be interrupted: a second and more). Until they have, the memory
            # they hold isn't free, and the new picture would be held smaller for it.
            self._settle()
            if token != self.open_token:
                continue        # a newer picture has been asked for since: that one, then
            result = self._open_one(path)
            if isinstance(result, tuple) and token != self.open_token:
                self._retire(result[0])
                continue
            self._taken.clear()
            self._post(token, path, "store", result)
            if isinstance(result, tuple):
                # Until the window has put it on screen (and told the one it
                # replaces to stop), or let it go, the next can't be budgeted.
                self._taken.wait(10)

    def _open_one(self, path):
        """ImageStore.open on the opener thread: (store, its ScreenColour) or the exception."""
        try:
            engine = ENGINE.get()
            old = self.store
            # The picture on screen gives its memory back when this one replaces it.
            freed = old.nbytes if old else 0
            store = engine.ImageStore.open(path, ram=engine.available_ram() + freed)
            old = None
        except BaseException as exc:
            return exc
        # Still off the UI thread: how its colours get to the screen and what
        # its profile is called. The first of either brings in the colour engine.
        try:
            colour = ScreenColour.for_store(store)
            store.profile
        except Exception:
            colour = None   # a profile nothing can be done with: shown as export would save it, unconverted
        return store, colour

    def _retire(self, store):
        """Tell a store no longer wanted to stop loading; the opener waits for it (see _settle)."""
        store.cancel()
        with self._open_lock:
            if not store.done.is_set() and store not in self._retiring:
                self._retiring.append(store)

    def _settle(self, seconds=30.0):
        """Wait (on the opener thread) until every store told to stop has stopped,
        for `seconds` at most."""
        end = time.monotonic() + seconds
        while True:
            with self._open_lock:
                self._retiring = [s for s in self._retiring if not s.done.is_set()]
                first = self._retiring[0] if self._retiring else None
            left = end - time.monotonic()
            if first is None or left <= 0:
                return
            first.done.wait(min(left, 1.0))
            first = None

    def _post(self, token, path, what, result):
        self.inbox.put((token, path, what, result))
        try:
            self.arrived.emit()     # from a background thread: delivered on the window's own
        except RuntimeError:
            pass                    # the window has gone

    def _take(self):
        """Handle what the background threads have delivered. Until the window
        is on screen a failure is kept back (see _now_up), so that its message
        box comes up over the window rather than instead of it."""
        held = []
        try:
            while True:
                item = self.inbox.get_nowait()
                token, path, what, result = item
                if what == "preview":
                    self._preview_read(token, result)
                elif not self.up and isinstance(result, BaseException):
                    held.append(item)
                else:
                    self._opened(token, path, result)
        except queue.Empty:
            pass
        for item in held:
            self.inbox.put(item)

    def _now_up(self):
        self.up = True
        self._take()

    def showEvent(self, event):
        super().showEvent(event)
        # The window is about to be painted for the first time. Whatever the
        # background threads finished while Windows was creating it goes into
        # that first frame, rather than waiting its turn in the event queue.
        self._take()
        if not self.up:
            QtCore.QTimer.singleShot(0, self._now_up)   # runs once show() has finished

    def _preview_read(self, token, preview):
        if token != self.open_token:
            return
        if self.pending_path:                   # the file is still being opened
            self.pending_preview = preview
            self.canvas.show_waiting(preview)
        elif self.loading and self.canvas.preview is None:
            self.canvas.preview = preview       # open, with pixels still to come
            self.canvas.update()

    def _watch_load(self, store):
        store.done.wait()
        try:
            self.load_ended.emit()
        except RuntimeError:
            pass                    # the window has gone

    def _opened(self, token, path, result):
        """An image asked for with open_path has been opened (result is the
        ImageStore and its ScreenColour or None) or couldn't be (the exception)."""
        try:
            self._show_opened(token, path, result)
        finally:
            if isinstance(result, tuple):
                self._taken.set()       # the opener may go on to the next picture asked for

    def _show_opened(self, token, path, result):
        opened = isinstance(result, tuple)
        if token != self.open_token:      # another image was asked for meanwhile
            if opened:
                self._retire(result[0])
            return
        self.pending_path = None
        self.canvas.show_waiting(None)
        self.load_bar.setRange(0, 100)
        name = os.path.basename(path)
        if not opened:
            if not self.loading:
                self.load_bar.hide()
            if self.dock is not None:
                self.export_btn.setEnabled(bool(self.canvas.box))
            self.say(self.loaded_note if self.store and not self.canvas.box else None)
            if im is None:      # not the file's fault: the engine itself didn't load
                text = plain_words(result, "start")
            else:
                text = f"Can't open {name}:\n{plain_words(result, 'open')}"
            QtWidgets.QMessageBox.critical(self, APP_NAME, text)
            return
        (store, colour), old = result, self.store
        if old:
            self._retire(old)
        self.store = store
        self.canvas.set_store(store, self.pending_preview, colour)   # (read on its own thread, if it is in yet)
        self.pending_preview = None
        self.loading = True
        self.seen_version = -1
        self.last_export = None
        if self.dock is not None:
            self.view_btn.setEnabled(False)
            self.folder_btn.setEnabled(False)
            self.progress.setValue(0)
            self._describe_image()
        self.load_bar.setValue(0)
        self.load_bar.show()
        self.setWindowTitle(f"{name} – {APP_NAME}")
        self.say(f"Loading {name}…")
        self.show_warning()
        self.update_zoom_label()
        if self.crop_on():
            self.new_box()
        self.update_readout()
        self.timer.setInterval(10)     # follow the load closely; back to 30 ms when it ends
        # Told the moment the last pixels land, rather than at the next tick.
        threading.Thread(target=self._watch_load, args=(store,), daemon=True).start()
        self.tick()

    def tick(self):
        """Runs ~30 times a second: follow a load in progress and a running export."""
        s = self.store
        if self.loading and s:
            if s.version != self.seen_version:
                self.seen_version = s.version
                self.load_bar.setValue(int(s.progress * 100))
                self.show_warning()     # (it can come at any time while the file is read)
                self.canvas.update()
            if s.done.is_set():
                self.loading = False
                self.timer.setInterval(30)
                if not self.busy and not self.pending_path:
                    self.load_bar.hide()
                self.show_warning()
                self.canvas.update()
                name = os.path.basename(s.path)
                if s.error:
                    self.loaded_note = f"Couldn't read {name}."
                    self.say(self.loaded_note)
                    QtWidgets.QMessageBox.critical(
                        self, APP_NAME, f"Couldn't read {name}:\n{plain_words(s.error, 'read')}")
                elif not s.cancelled:
                    took = time.perf_counter() - self.opened_at
                    note = "" if s.top == 0 else (f"  ·  too big for free memory: held at "
                                                  f"1/{2 ** s.top} resolution")
                    if self.canvas.colour is not None:
                        note += f"  ·  {self.canvas.colour.note}"
                    self.loaded_note = (f"Loaded {s.width:,} × {s.height:,} px in {took:.1f} s "
                                        f"({s.how}){note}")
                    self.say(self.loaded_note if not self.canvas.box else None)
                    # Then, with the picture on screen: its preview for next time, and
                    # the libraries a save needs, so the first export doesn't wait for them.
                    threading.Thread(target=lambda: (im.save_preview(s), im.warm_up()),
                                     daemon=True).start()
        try:
            while True:
                kind, payload = self.events.get_nowait()
                if kind == "progress":
                    self.show_progress(payload)
                else:
                    payload()
        except queue.Empty:
            pass

    def show_progress(self, percent):
        """Progress of a save, in the crop panel and the status bar. Below zero
        means "working, can't say how far along"."""
        for bar in (self.load_bar,) if self.dock is None else (self.progress, self.load_bar):
            if percent < 0:
                bar.setRange(0, 0)
            else:
                bar.setRange(0, 100)
                bar.setValue(int(percent))

    # -- crop tool on / off --------------------------------------------------

    def toggle_crop(self):
        if not self._panel():
            self.crop_action.setChecked(False)
            return
        on = self.crop_on()
        self.dock.setVisible(on)
        if on and self.store:
            self.new_box()
        elif not on:
            self.canvas.box = None
            if self.canvas.drag and self.canvas.drag[0] != "pan":
                self.canvas.release()    # a drag of the box under way ends with it
        self.export_btn.setEnabled(bool(self.canvas.box) and not self.busy)
        self.sync_overlay()
        self.update_readout()
        self.say()
        # Let the layout settle, then refit so the picture uses the new space.
        if self.canvas.fitted:
            QtCore.QTimer.singleShot(0, self.canvas.fit_view)

    def new_box(self):
        """A fresh, largest-possible crop box for the image now open."""
        s = self.store
        if self.mode() == "print":
            # A print starts in the orientation that matches the picture; a
            # screen keeps the shape it has.
            w, h = self.print_size()
            if (s.width >= s.height) != (w >= h):
                self.w_edit.setText(_fmt_num(h))
                self.h_edit.setText(_fmt_num(w))
        self.canvas.box = im.CropBox(s.width, s.height, self.aspect())
        self.export_btn.setEnabled(not self.busy)
        self.sync_overlay()
        self.on_box_changed()

    def request_cancel(self):
        """Esc or the Cancel button during a save."""
        if not self.busy or self.cancel.is_set():
            return
        self.cancel.set()
        spec = self.saving
        if spec is not None and not spec.can_cancel:
            # The truth, rather than a "cancelling" that then sits there: this
            # encoder takes the whole picture in one call and can't be interrupted.
            self.say(f"Cancelling…  {spec.name} can't be stopped part-way, so this waits for its "
                     "encoder to finish; nothing will be saved.")
        else:
            self.say("Cancelling…")

    def on_escape(self):
        if self.isFullScreen():
            self.toggle_fullscreen()
        elif self.busy:
            self.request_cancel()
        elif self.crop_on():
            self.crop_action.setChecked(False)
            self.toggle_crop()

    def toggle_fullscreen(self):
        full = not self.isFullScreen()
        self.toolbar.setVisible(not full)
        self.statusBar().setVisible(not full)
        if full:
            self.showFullScreen()
        else:
            self.showNormal()

    # -- output size ---------------------------------------------------------

    def print_size(self):
        """(width, height) in inches; falls back to 36 x 24 on bad input."""
        try:
            w, h = float(self.w_edit.text()), float(self.h_edit.text())
            if w > 0 and h > 0:
                return w, h
        except ValueError:
            pass
        return 36.0, 24.0

    def screen_size(self):
        """(width, height) in pixels; falls back to 1920 x 1080 on bad input."""
        try:
            w, h = int(float(self.sw_edit.text())), int(float(self.sh_edit.text()))
            if w > 0 and h > 0:
                return w, h
        except ValueError:
            pass
        return 1920, 1080

    def aspect(self):
        w, h = self.print_size() if self.mode() == "print" else self.screen_size()
        return w / h

    def apply_aspect(self):
        self.with_box(lambda b: b.set_aspect(self.aspect()))
        self.sync_overlay()
        self.update_readout()

    def on_mode(self):
        self.pages.setCurrentIndex(0 if self.mode() == "print" else 1)
        self.safe_check.setEnabled(self.mode() == "print")
        self.apply_aspect()

    def on_size_preset(self):
        label = self.size_box.currentText()
        if label == "Custom":
            return
        a, b = (float(v) for v in label.split("x"))
        w, h = self.print_size()
        landscape = w >= h
        short, long_ = min(a, b), max(a, b)
        self.w_edit.setText(_fmt_num(long_ if landscape else short))
        self.h_edit.setText(_fmt_num(short if landscape else long_))
        self.apply_aspect()

    def on_size_typed(self):
        w, h = self.print_size()
        label = f"{_fmt_num(min(w, h))} x {_fmt_num(max(w, h))}"
        self.size_box.setCurrentText(label if label in SIZES else "Custom")
        self.apply_aspect()

    def on_screen_preset(self):
        m = re.match(r"\s*(\d+)\s*x\s*(\d+)", self.screen_box.currentText())
        if m:
            self.sw_edit.setText(m.group(1))
            self.sh_edit.setText(m.group(2))
            self.apply_aspect()

    def on_screen_typed(self):
        self._match_screen_label()
        self.apply_aspect()

    def _match_screen_label(self):
        w, h = self.screen_size()
        match = next((l for l in self.screen_labels if l.startswith(f"{w} x {h} ")), "Custom")
        self.screen_box.setCurrentText(match)

    def swap_orientation(self):
        a, b = (self.w_edit, self.h_edit) if self.mode() == "print" else (self.sw_edit, self.sh_edit)
        first, second = a.text(), b.text()
        a.setText(second)
        b.setText(first)
        if self.mode() == "screen":
            self._match_screen_label()
        self.apply_aspect()

    # -- readouts ------------------------------------------------------------

    def sync_overlay(self):
        """Push the grid and trim-safe choices to the picture."""
        self.canvas.thirds = self.thirds_check.isChecked()
        self.canvas.safe = None
        if self.safe_check.isChecked() and self.mode() == "print":
            pw, ph = self.print_size()
            self.canvas.safe = (1 - 2 * SAFE_MARGIN_IN / pw, 1 - 2 * SAFE_MARGIN_IN / ph)
        self.canvas.update()

    def on_box_changed(self):
        box = self.canvas.box
        if box:
            self.angle_spin.blockSignals(True)
            self.angle_spin.setValue(round(box.angle, 2))
            self.angle_spin.blockSignals(False)
        self.update_readout()

    def target_ppi(self):
        """Chosen PPI as a float, None for native, or 'bad' if unreadable."""
        text = self.ppi_box.currentText().strip()
        if text.lower().startswith("native"):
            return None
        try:
            value = float(text)
        except ValueError:
            return "bad"
        return value if value > 0 else "bad"

    def output_plan(self):
        """(out_w, out_h, ppi_tag) for an export now, or an error message string."""
        w, h = self.canvas.box.dims()
        if self.mode() == "screen":
            ow, oh = self.screen_size()
            return ow, oh, SCREEN_PPI_TAG
        ppi = self.target_ppi()
        if ppi == "bad":
            return "Enter a PPI number, or pick Native."
        pw, ph = self.print_size()
        ow, oh = im.output_size(w, h, pw, ph, ppi)
        return ow, oh, ow / pw

    def _note(self, text, colour):
        self.res_note.setText(text)
        self.res_note.setStyleSheet(f"color: {colour};")

    def update_readout(self):
        if self.dock is None:
            return
        box = self.canvas.box
        if not (self.store and box):
            self.crop_label.setText("")
            self.res_label.setText("")
            self.res_note.setText("")
            return
        w, h = box.dims()
        level = im.is_level(box.angle)
        text = f"{w:,.0f} × {h:,.0f} source px"
        if not level:
            text += f", turned {_fmt_angle(box.angle)}°"
        self.crop_label.setText(text)

        plan = self.output_plan()
        if isinstance(plan, str):
            pw, ph = self.print_size()
            self.res_label.setText(f"Source detail at this size: {w / pw:,.0f} PPI")
            self._note(plan, RED)
            return
        ow, oh, ppi_tag = plan
        raw_mb = ow * oh * 3 / 1024**2
        out_line = f"Output: {ow:,} × {oh:,} px ({ow * oh / 1e6:,.1f} MP, {raw_mb:,.0f} MB raw)"
        spec = self.fmt()
        # The format's own limits: so many pixels a side, or (QOI) so many in all.
        too_big = bool(spec.max_side) and max(ow, oh) > spec.max_side
        limit = f"Too big for {spec.name} (limit {spec.max_side:,} px a side): use TIFF or PNG"
        if not too_big and spec.max_pixels and ow * oh > spec.max_pixels:
            too_big = True
            limit = f"Too big for {spec.name} (limit {spec.max_pixels:,} pixels in all): use TIFF or PNG"
        same = (ow, oh) == (round(w), round(h))
        kept = ("Every source pixel kept, no resampling." if level else
                "Same pixel count as the crop (turning resamples it).")

        if self.mode() == "screen":
            self.res_label.setText(out_line)
            if too_big:
                self._note(limit + ".", RED)
            elif same:
                self._note(kept, GREEN)
            elif ow > w * 1.001:
                self._note(f"The box is smaller than the screen: blown up {ow / w:.2f}×, "
                           "so it will look soft. Make the box bigger.", AMBER)
            else:
                self._note(f"Scaled down {w / ow:,.1f}× from the source: full sharpness.", GREEN)
            return

        pw, ph = self.print_size()
        native = w / pw
        self.res_label.setText(f"Source detail at this size: {native:,.0f} PPI\n{out_line}")
        if too_big:
            self._note(limit + ", or a lower PPI.", RED)
        elif same:
            self._note(kept, GREEN)
        elif ppi_tag > native * 1.001:
            self._note(f"Upsampling {ppi_tag / native:.2f}×: bigger file, no extra detail. "
                       f"Real detail tops out at {native:,.0f} PPI.", AMBER)
        elif ppi_tag < PPI_MIN_OK:
            self._note(f"Below {PPI_MIN_OK} PPI: most print labs warn here.", RED)
        elif ppi_tag < PPI_RECOMMENDED:
            self._note(f"Below the usual recommended {PPI_RECOMMENDED} PPI.", AMBER)
        else:
            self._note(f"Downsampling to {ppi_tag / native:.0%} of the source's linear "
                       "resolution.", GREEN)

    # -- export --------------------------------------------------------------

    def ask_save_path(self, name, spec):
        path, _ = QtWidgets.QFileDialog.getSaveFileName(
            self, "Export", os.path.join(os.path.dirname(self.store.path), name + spec.ext),
            f"{spec.label} (*{spec.ext})")
        return path

    def ask_save_as(self, start, filters, chosen):
        """(path, filter picked) from the Save as dialog."""
        return QtWidgets.QFileDialog.getSaveFileName(self, "Save as", start, ";;".join(filters),
                                                     chosen)

    def ask_save_options(self, spec, summary):
        """(quality, lossless) for a lossy format, or None if cancelled."""
        dialog = SaveOptions(self, spec, self.quality[spec.key], self.lossless[spec.key], summary)
        if dialog.exec() != QtWidgets.QDialog.DialogCode.Accepted:
            return None
        return dialog.values()

    def can_save_now(self):
        return bool(self.store) and not self.busy and not self.pending_path

    def refuse_overwrite(self, out):
        if os.path.abspath(out).lower() != os.path.abspath(self.store.path).lower():
            return False
        QtWidgets.QMessageBox.critical(
            self, APP_NAME, "Pick a different name: that would overwrite the original.")
        return True

    def start_export(self):
        """Export the crop box at the size chosen in the panel."""
        box = self.canvas.box
        if not (self.can_save_now() and box):
            return
        plan = self.output_plan()
        if isinstance(plan, str):
            QtWidgets.QMessageBox.critical(self, APP_NAME, plan)
            return
        ow, oh, ppi_tag = plan
        mode = self.mode()
        spec = self.fmt()
        try:
            im.check_size(spec, ow, oh, lossless=bool(spec.lossless and self.lossless_check.isChecked()))
        except ValueError as exc:
            QtWidgets.QMessageBox.critical(self, APP_NAME, plain_words(exc, "save"))
            return
        stem = os.path.splitext(os.path.basename(self.store.path))[0]
        if mode == "print":
            pw, ph = self.print_size()
            name = f"{stem}_{_fmt_num(pw)}x{_fmt_num(ph)}in_{round(ppi_tag)}ppi"
        else:
            name = f"{stem}_{ow}x{oh}"
        if not im.is_level(box.angle):
            name += f"_rot{_fmt_angle(box.angle)}"
        out = self.ask_save_path(name, spec)
        if not out or self.refuse_overwrite(out):
            return
        self.run_save(out, spec, mode, dict(
            box=box.as_tuple(), out_size=(ow, oh), ppi_tag=ppi_tag, angle=box.angle,
            quality=self.q_spin.value(), lossless=self.lossless_check.isChecked(),
            colour="srgb" if self.colour_box.currentIndex() == 1 else "auto",
            linear=self.linear_check.isChecked()))

    def save_as(self):
        """Save the whole image, every pixel, in another format."""
        if not self.can_save_now() or not self._panel():   # (the save settings and progress bar live in the panel)
            return
        s = self.store
        specs = list(im.formats.SAVE.values())
        filters = [f"{f.label} (*{f.ext})" for f in specs]
        last = im.formats.SAVE.get(self.settings.value("save_as_format", "png"), specs[0])
        stem = os.path.splitext(s.path)[0]
        out, chosen = self.ask_save_as(stem + last.ext, filters, filters[specs.index(last)])
        if not out:
            return
        # A typed extension decides the format; otherwise the type picked in the list does.
        spec = im.formats.format_for_path(out)
        if spec is None:
            spec = specs[filters.index(chosen)] if chosen in filters else last
            out += spec.ext
        if self.refuse_overwrite(out):
            return
        try:
            im.check_size(spec, s.width, s.height)
        except ValueError as exc:
            QtWidgets.QMessageBox.critical(self, APP_NAME, plain_words(exc, "save"))
            return
        quality, lossless = self.quality[spec.key], self.lossless[spec.key]
        if spec.quality:
            summary = f"{os.path.basename(out)}\n{s.width:,} × {s.height:,} px"
            if s.bits > 8:
                summary += f"\nThe {s.bits}-bit original is saved with 8 bits per channel."
            choice = self.ask_save_options(spec, summary)
            if choice is None:
                return
            quality, lossless = choice
            try:
                # Lossy WebP holds fewer pixels than lossless: known only now.
                im.check_size(spec, s.width, s.height, lossless=bool(lossless))
            except ValueError as exc:
                QtWidgets.QMessageBox.critical(self, APP_NAME, plain_words(exc, "save"))
                return
            self.remember_quality(spec, quality, lossless)
            if spec.key == self.fmt().key:
                self.on_format()
        self.settings.setValue("save_as_format", spec.key)
        self.run_save(out, spec, "save", dict(quality=quality, lossless=lossless))

    def run_save(self, out, spec, mode, options):
        """Write a file on another thread, following it in the progress bars."""
        store = self.store
        self.busy = self.canvas.locked = True
        self.saving = spec
        self.cancel.clear()
        self.show_progress(0)
        self.load_bar.show()
        self.export_btn.setEnabled(False)
        self.cancel_btn.setEnabled(True)
        if spec.can_cancel:
            self.say(f"Saving {os.path.basename(out)}…  (Esc cancels)")
        else:
            # Esc is not promised where it can't be kept: see request_cancel.
            self.say(f"Saving {os.path.basename(out)}…  ({spec.name} is encoded in one go and can't "
                     "be stopped part-way: Esc only takes effect when that has finished)")

        def finish(callback):
            self.busy = self.canvas.locked = False
            self.saving = self.save_thread = self.save_part = None
            self.cancel_btn.setEnabled(False)
            self.export_btn.setEnabled(bool(self.canvas.box))
            self.show_progress(0)
            if not self.loading and not self.pending_path:
                self.load_bar.hide()
            callback()
            if self.close_after_save:
                # The window was closed during the save (see closeEvent): now it goes.
                QtCore.QTimer.singleShot(0, self.close)

        def done(info):
            self.progress.setValue(100)
            self.last_export = info["path"]
            size = info["bytes"]
            dims = f"{info['width']:,} × {info['height']:,} px"
            if mode == "print":
                dims += f" at {info['ppi']:,.0f} PPI"
            text = (f"Saved {os.path.basename(info['path'])}  ·  {dims}  ·  {_fmt_bytes(size)}  ·  "
                    f"{info['seconds']:.1f} s  ·  colour: {info['colour']}")
            if mode == "print" and size > UPLOAD_LIMIT:
                text += "  ·  over 2 GB, more than many print labs accept: lower the PPI or use JPEG"
            self.say(text)
            self.view_btn.setEnabled(True)
            self.folder_btn.setEnabled(True)

        def failed(exc):
            if isinstance(exc, im.Cancelled):
                self.say("Save cancelled.")
            else:
                name = os.path.basename(out)
                self.say(f"{name} was not saved.")
                QtWidgets.QMessageBox.critical(self, APP_NAME,
                                               f"Couldn't save {name}:\n{plain_words(exc, 'save')}")

        def work():
            try:
                info = im.export_image(
                    store, out, fmt=spec.key, cancel=self.cancel,
                    on_progress=lambda p: self.events.put(("progress", p)), **options)
            except BaseException as exc:  # reported on the UI thread
                self.events.put(("call", lambda exc=exc: finish(lambda: failed(exc))))
            else:
                self.events.put(("call", lambda: finish(lambda: done(info))))

        # Kept, with the name of the unfinished file it writes, so that the window
        # isn't closed under it (closeEvent) and nothing is left behind if the
        # program ends some other way (leave_no_part).
        self.save_part = im.formats.long_path(out) + ".part"
        self.save_thread = threading.Thread(target=work, daemon=True, name="save")
        self.save_thread.start()

    def ask_close_during_save(self):
        """The window is being closed while a file is saved: "finish" (close when
        it is saved), "stop" (stop the save and close) or None (stay open)."""
        spec = self.saving
        name = os.path.basename(self.save_part or "")[:-len(".part")] or "The picture"
        box = QtWidgets.QMessageBox(self)
        box.setIcon(QtWidgets.QMessageBox.Icon.Question)
        box.setWindowTitle(APP_NAME)
        box.setText(f"{name} is still being saved.")
        if spec is None or spec.can_cancel:
            box.setInformativeText("Let the save finish and close then, or stop it and close now: "
                                   "nothing is saved if it is stopped.")
        else:
            box.setInformativeText(f"{spec.name} is encoded in one go and can't be stopped part-way, so "
                                   "either way the window closes when its encoder has finished. Let it "
                                   "finish to keep the file; stop it and nothing is saved.")
        role = QtWidgets.QMessageBox.ButtonRole
        finish = box.addButton("Finish saving, then close", role.AcceptRole)
        stop = box.addButton("Stop saving and close", role.DestructiveRole)
        keep = box.addButton("Keep the window open", role.RejectRole)
        box.setDefaultButton(keep)
        box.setEscapeButton(keep)
        box.exec()
        return {finish: "finish", stop: "stop"}.get(box.clickedButton())

    def leave_no_part(self, seconds=10.0):
        """At exit, with a save still running (the program is ending some other
        way than through its window): stop it, give it `seconds` to clean up,
        then remove its unfinished file if it is still there."""
        try:
            thread, part = self.save_thread, self.save_part
            if thread is None:
                return
            self.cancel.set()
            thread.join(seconds)
            if part and os.path.exists(part):
                os.remove(part)
        except Exception:
            pass    # (e.g. still held open by an encoder that hasn't finished: nothing more can be done)

    def open_result(self):
        if not self.last_export:
            return
        try:
            if not self.last_export.lower().endswith(im.formats.READ_EXTS):
                os.startfile(self.last_export)   # e.g. a PDF: whatever Windows opens it with
            elif FROZEN:
                subprocess.Popen([sys.executable, self.last_export])
            else:
                subprocess.Popen([sys.executable, os.path.abspath(__file__), self.last_export])
        except OSError as exc:
            name = os.path.basename(self.last_export)
            QtWidgets.QMessageBox.critical(
                self, APP_NAME, f"Windows couldn't open {name} ({exc.strerror or exc}). The file may have "
                                "been moved or deleted, or no program is set up to open this kind of file.")

    def show_result(self):
        if not self.last_export:
            return
        try:
            subprocess.Popen(["explorer", "/select,", os.path.normpath(self.last_export)])
        except OSError as exc:
            QtWidgets.QMessageBox.critical(
                self, APP_NAME, f"Windows couldn't open the folder ({exc.strerror or exc}). The file is "
                                f"at:\n{self.last_export}")

    # -- window events -------------------------------------------------------

    def dragEnterEvent(self, event):
        if event.mimeData().hasUrls():
            event.acceptProposedAction()

    def dropEvent(self, event):
        files = [u.toLocalFile() for u in event.mimeData().urls() if u.isLocalFile()]
        if files:
            self.open_path(files[0])

    @QtCore.Slot()
    def after_show(self):
        """Runs as soon as the window is up (see main)."""
        try:
            windows_relaunch_info(self)
        except Exception:
            pass  # only affects pinning to the taskbar

    def closeEvent(self, event):
        if self.busy:
            # A file is being saved: closing now would end the program under it,
            # losing the save without a word and maybe leaving its unfinished
            # file behind. Ask; then close when the save has ended (run_save).
            choice = self.ask_close_during_save()
            event.ignore()
            self.close_after_save = choice is not None
            spec = self.saving
            if choice == "stop":
                self.request_cancel()
                if spec is None or spec.can_cancel:
                    self.say("Cancelling…  The window closes when the save has stopped.")
                else:
                    self.say(f"Cancelling…  {spec.name} can't be stopped part-way: the window closes "
                             "when its encoder has finished, and nothing will be saved.")
            elif choice == "finish":
                name = os.path.basename(self.save_part or "")[:-len(".part")]
                self.say(f"Saving {name}…  The window closes when it is saved.")
            return
        if not self.isFullScreen():
            self.settings.setValue("geometry", self.saveGeometry())
        self.open_token += 1   # an image still being opened is no longer wanted
        if self.store:
            self.store.cancel()
        self.cancel.set()
        super().closeEvent(event)


def dark_palette():
    c = QtGui.QColor
    role = QtGui.QPalette.ColorRole
    pal = QtGui.QPalette()
    for r, colour in ((role.Window, c(37, 37, 40)), (role.WindowText, c(225, 225, 230)),
                      (role.Base, c(26, 26, 29)), (role.AlternateBase, c(45, 45, 49)),
                      (role.Text, c(225, 225, 230)), (role.Button, c(52, 52, 57)),
                      (role.ButtonText, c(225, 225, 230)), (role.ToolTipBase, c(52, 52, 57)),
                      (role.ToolTipText, c(225, 225, 230)), (role.Highlight, c(64, 120, 220)),
                      (role.HighlightedText, c(255, 255, 255)), (role.PlaceholderText, c(140, 140, 146))):
        pal.setColor(r, colour)
    disabled = QtGui.QPalette.ColorGroup.Disabled
    for r in (role.WindowText, role.Text, role.ButtonText):
        pal.setColor(disabled, r, c(120, 120, 126))
    return pal


APP_ID = "DeepFieldViewer.Viewer"


def windows_app_identity():
    """Make Windows treat this as its own app rather than as Python: a taskbar
    button of its own, with this app's icon instead of Python's."""
    try:
        import ctypes
        ctypes.windll.shell32.SetCurrentProcessExplicitAppUserModelID(APP_ID)
    except Exception:
        pass


def windows_relaunch_info(window):
    """Tell the taskbar what to start when the window is pinned: the launcher
    exe with its icon and name, rather than pythonw with a script."""
    import ctypes
    from ctypes import wintypes
    here = HERE
    exe = sys.executable if FROZEN else os.path.join(here, f"{APP_NAME}.exe")
    if not os.path.exists(exe):
        return

    class GUID(ctypes.Structure):
        _fields_ = [("a", ctypes.c_ulong), ("b", ctypes.c_ushort), ("c", ctypes.c_ushort),
                    ("d", ctypes.c_ubyte * 8)]

    class PROPERTYKEY(ctypes.Structure):
        _fields_ = [("fmtid", GUID), ("pid", wintypes.DWORD)]

    class PROPVARIANT(ctypes.Structure):
        _fields_ = [("vt", ctypes.c_ushort), ("r1", ctypes.c_ushort), ("r2", ctypes.c_ushort),
                    ("r3", ctypes.c_ushort), ("value", ctypes.c_wchar_p), ("pad", ctypes.c_void_p)]

    def guid(text):
        g = GUID()
        ctypes.oledll.ole32.CLSIDFromString(text, ctypes.byref(g))
        return g

    shell32 = ctypes.windll.shell32
    shell32.SHGetPropertyStoreForWindow.argtypes = [wintypes.HWND, ctypes.POINTER(GUID),
                                                    ctypes.POINTER(ctypes.c_void_p)]
    store = ctypes.c_void_p()
    iid = guid("{886D8EEB-8CF2-4446-8D02-CDBA1DBDCF99}")  # IPropertyStore
    if shell32.SHGetPropertyStoreForWindow(int(window.winId()), ctypes.byref(iid),
                                           ctypes.byref(store)) != 0:
        return
    vtable = ctypes.cast(ctypes.cast(store, ctypes.POINTER(ctypes.c_void_p))[0],
                         ctypes.POINTER(ctypes.c_void_p))
    set_value = ctypes.WINFUNCTYPE(ctypes.c_long, ctypes.c_void_p, ctypes.POINTER(PROPERTYKEY),
                                   ctypes.POINTER(PROPVARIANT))(vtable[6])
    commit = ctypes.WINFUNCTYPE(ctypes.c_long, ctypes.c_void_p)(vtable[7])
    release = ctypes.WINFUNCTYPE(ctypes.c_ulong, ctypes.c_void_p)(vtable[2])
    appusermodel = "{9F4C2855-9F79-4B39-A8D0-E1D42DE1D5F3}"
    try:
        # RelaunchCommand (2), RelaunchIconResource (3), RelaunchDisplayNameResource (4)
        # only count once the window's own ID (5) is set; that ID goes last.
        # The icon comes from icon.ico, not the exe: Windows caches an exe's icon
        # by path and keeps showing an old one after the exe is rebuilt.
        icon = os.path.join(here, "icon.ico")
        icon_res = f"{icon},0" if os.path.exists(icon) else f"{exe},0"
        for pid, text in ((2, f'"{exe}"'), (3, icon_res), (4, APP_NAME), (5, APP_ID)):
            key = PROPERTYKEY(guid(appusermodel), pid)
            value = PROPVARIANT(vt=31, value=text)  # VT_LPWSTR
            set_value(store, ctypes.byref(key), ctypes.byref(value))
        commit(store)
    finally:
        release(store)


def self_test(image, out_dir):
    """`Deep Field Viewer.exe --self-test IMAGE OUTDIR`: load IMAGE, export it a
    few ways into OUTDIR and write self-test.json there. Checks a packaged build
    works without anyone clicking through it."""
    import json
    import math
    import imaging
    import numpy as np
    native, formats = imaging.native, imaging.formats
    report = {"version": __version__, "frozen": bool(FROZEN), "ok": False}
    os.makedirs(out_dir, exist_ok=True)

    def opened(path):
        back = imaging.ImageStore.open(path)
        back.done.wait()
        if back.error:
            raise back.error
        return back

    def native_round_trip():
        """Save a small picture with a soft blob at a known place between pixels
        as PNG, open it, save a resized and a turned crop of it, open those, and
        see that the blob is where arithmetic says: every routine dfv_core.dll
        has in the app (or, without the DLL, what stands in for it) has then
        had the pixels through it. Returns what did each job."""
        w, h, bx, by = 600, 400, 300.3, 200.7
        x, y = np.arange(w)[None, :], np.arange(h)[:, None]
        blob = np.round(20 + 200 * np.exp(-((x - bx) ** 2 + (y - by) ** 2) / (2 * 9.0 ** 2))).astype(np.uint8)
        source = os.path.join(out_dir, "native-source.png")
        formats.write_png(source, np.repeat(blob[:, :, None], 3, 2), ppi=300)
        layout = formats.read_png_slabs(source)
        small = opened(source)
        if small.how != "parallel PNG" or not (small.full[:, :, 0] == blob).all():
            raise ValueError(f"native-source.png came back wrong ({small.how})")
        done = {"png": f"dfSL version {layout['version']}, read as {small.how}"}
        for name, box, angle, size in (("native-resized.png", (300.0, 200.0, 400.0, 300.0), 0.0, (292, 219)),
                                       ("native-turned.png", (300.0, 200.0, 300.0, 200.0), 10.0, (219, 146))):
            info = imaging.export_image(small, os.path.join(out_dir, name), box, size, angle=angle, fmt="png")
            light = opened(info["path"]).full[:, :, 0].astype(float) - 20
            light[light < 0] = 0
            yy, xx = np.mgrid[0:size[1], 0:size[0]]
            t, scale = math.radians(angle), size[0] / box[2]
            dx, dy = bx + 0.5 - box[0], by + 0.5 - box[1]      # from the box's centre to the blob's
            want = (size[0] / 2 + (dx * math.cos(t) + dy * math.sin(t)) * scale - 0.5,
                    size[1] / 2 + (dy * math.cos(t) - dx * math.sin(t)) * scale - 0.5)
            off = max(abs((xx * light).sum() / light.sum() - want[0]), abs((yy * light).sum() / light.sum() - want[1]))
            done[name] = {"resampler": info["resampler"], "off_px": round(float(off), 4)}
            if off > 0.05:
                raise ValueError(f"{name}: the picture is {off:.3f} px from where it should be")
            if info["resampler"] != ("dfv_core" if native.available else "libvips"):
                raise ValueError(f"{name} was resampled by {info['resampler']}, with dfv_core.dll "
                                 f"{'loaded' if native.available else 'missing'}")
        return done

    try:
        t = time.perf_counter()
        store = opened(image)
        report["load"] = {"seconds": round(time.perf_counter() - t, 2), "how": store.how,
                          "size": [store.width, store.height], "workers": imaging.worker_count()}
        report["half"] = ("native" if imaging._native_half else
                          "opencv" if imaging.cv2 else "numpy")
        # Which of the app's own native routines (dfv_core.dll) are doing the work, and what
        # is standing in for the rest. The app is complete without the DLL, only slower.
        dll = native.available
        report["native"] = {
            "dll": dll, "problem": native.why_unavailable,
            "cpu": {1: "SSE2", 2: "SSE4.1", 3: "AVX2"}.get(native.cpu_level()) if dll else None,
            "threads": native.pool_threads() if dll else None,
            "half": report["half"],
            "png_write": "native" if dll else "python",
            "png_read": "native" if dll else "python (version 1 files; version 2 through libvips)",
            "resize": "native" if dll else "libvips",
            "turned_crop": "native" if dll else "libvips",
        }
        report["native"]["round_trip"] = native_round_trip()
        report["exports"] = []
        for name, angle, aspect, size, fmt in (("print.jpg", 0.0, 1.5, (3600, 2400), "jpeg"),
                                               ("turned.jpg", 12.5, 16 / 9, (1920, 1080), "jpeg"),
                                               ("print.tif", 0.0, 1.5, (1800, 1200), "tiff"),
                                               ("wall.png", 0.0, 16 / 9, (1280, 720), "png")):
            w = imaging.max_box_width(store.width, store.height, aspect, angle)
            box = (store.width / 2, store.height / 2, w, w / aspect)
            info = imaging.export_image(store, os.path.join(out_dir, name), box, size, 300,
                                        angle=angle, fmt=fmt)
            report["exports"].append({k: info[k] for k in ("path", "width", "height", "bytes", "seconds",
                                                           "colour", "from_ram", "resampler")})
        # Every format: save a piece of the picture, open it again, compare.
        report["formats"] = []
        w, h = min(1600, store.width), min(1200, store.height)
        box = (store.width / 2, store.height / 2, w, h)
        x0, y0 = imaging.axis_crop_pixels(box, store.width, store.height)[:2]
        want = store.full[y0:y0 + h, x0:x0 + w]
        for key, spec in imaging.formats.SAVE.items():
            for lossless in ((False, True) if spec.lossless else (False,)):
                name = f"format-{key}{'-lossless' if lossless else ''}{spec.ext}"
                entry = {"format": key, "lossless": lossless}
                report["formats"].append(entry)
                info = imaging.export_image(store, os.path.join(out_dir, name), box, fmt=key,
                                            lossless=lossless)
                entry.update(bytes=info["bytes"], seconds=round(info["seconds"], 3))
                if key in ("pdf", "ico"):
                    continue   # write-only, or deliberately shrunk
                if (info.get("colour") or "").startswith("converted"):
                    # Saved as sRGB numbers on purpose, so not comparable with the
                    # file's own numbers; the colour tests check the conversion itself.
                    entry["compared"] = "no: " + info["colour"]
                    continue
                back = opened(info["path"])
                if (back.width, back.height) != (w, h):
                    raise ValueError(f"{name} came back {back.width} x {back.height}")
                diff = np.abs(back.full.astype(np.int16) - want)
                entry.update(how=back.how, max_diff=int(diff.max()), mean_diff=round(float(diff.mean()), 3))
                exact = lossless or not spec.quality
                if key != "gif" and (diff.max() > 0 if exact else diff.mean() > 6):
                    raise ValueError(f"{name} does not match what was saved: {entry}")
        report["ok"] = True
    except BaseException as exc:
        report["error"] = "".join(traceback.format_exception(exc))
    with open(os.path.join(out_dir, "self-test.json"), "w", encoding="utf-8") as fh:
        json.dump(report, fh, indent=2)
    return 0 if report["ok"] else 1


def main():
    if len(sys.argv) == 4 and sys.argv[1] == "--self-test":
        sys.exit(self_test(sys.argv[2], sys.argv[3]))
    # The engine's import starts now and runs alongside everything below.
    ENGINE.start()
    windows_app_identity()
    app = QtWidgets.QApplication(sys.argv[:1])
    app.setApplicationName(APP_NAME)
    app.setStyle("Fusion")
    app.setPalette(dark_palette())
    app.setApplicationVersion(__version__)
    icon = os.path.join(HERE, "icon.ico")
    if os.path.exists(icon):
        app.setWindowIcon(QtGui.QIcon(icon))
    window = Main(sys.argv[1] if len(sys.argv) > 1 else None)
    # show() is run by Qt's event loop rather than called from here. Called
    # from Python it would hold the interpreter for as long as Windows takes
    # to create the first window (100 ms and more: Qt asks Direct3D what the
    # graphics card is), and the engine's import and the first image's load,
    # going on in the background, would stand still for all of it.
    queued = Qt.ConnectionType.QueuedConnection
    QtCore.QMetaObject.invokeMethod(window, "show", queued)
    QtCore.QMetaObject.invokeMethod(window, "after_show", queued)   # taskbar details: these need the window's handle
    # A save is never left running when the program ends (closeEvent waits for it);
    # should the program end some other way, its unfinished file goes too.
    import atexit
    atexit.register(window.leave_no_part)
    sys.exit(app.exec())


def _log_crash(kind, value, tb):
    try:
        os.makedirs(DATA_DIR, exist_ok=True)
        with open(os.path.join(DATA_DIR, "error.log"), "a", encoding="utf-8") as fh:
            fh.write(time.strftime(f"%Y-%m-%d %H:%M:%S  version {__version__}\n"))
            traceback.print_exception(kind, value, tb, file=fh)
    except OSError:
        pass
    if sys.stderr is not None:  # the packaged exe has no console
        sys.__excepthook__(kind, value, tb)


if __name__ == "__main__":
    sys.excepthook = _log_crash
    main()
