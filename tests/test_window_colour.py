"""Colour on the screen: a picture whose profile is not sRGB (Adobe RGB, Display
P3, a grey gamma, a profile made of tables) is painted converted to sRGB, so
what is shown is what a save writes. The cached preview and the pixel read-out
agree with it; sRGB pictures and profiles that can't be used are painted as
they are; and converting changes colours only, never where a pixel lands.

Runs itself a second time at 150% display scaling, where a screen pixel is not
a whole number of window units.
"""
import os
import subprocess
import sys

import _window
from _window import app_module, at, open_in, painted, pump, wait

import tifffile

from _util import grey_profile, im, np, rgb_profile, table_profile, tmp, to_srgb

SCALED = os.environ.get("QT_SCALE_FACTOR") == "1.5"
ScreenColour = app_module.ScreenColour


def littlecms(icc, pixels):
    """A whole picture from a profile to sRGB, as export's colour engine does it."""
    return ScreenColour._littlecms(icc, np.ascontiguousarray(pixels), "L" if pixels.ndim == 2 else "RGB")


def worst(a, b):
    return int(np.abs(np.asarray(a, int) - np.asarray(b, int)).max())


# The chart of the report that found this: 64 patches of saturated and pastel tones.
vals = (40, 110, 180, 250)
patches = np.array([(r, g, b) for r in vals for g in vals for b in vals], np.uint8).reshape(8, 8, 3)
PATCH = 32
chart = np.repeat(np.repeat(patches, PATCH, 0), PATCH, 1)       # 256 x 256
centres = [(PATCH // 2 + PATCH * i, PATCH // 2 + PATCH * j) for i in range(8) for j in range(8)]    # (x, y)

adobe = rgb_profile("Adobe RGB (1998)", "adobe", 2.19921875)
p3 = rgb_profile("Display P3", "p3", 2.2)
srgb = im.srgb_profile_bytes()
gamma18 = grey_profile("Gray Gamma 1.8", 1.8)


def chart_file(name, icc, pixels=chart):
    path = tmp(name)
    tifffile.imwrite(path, pixels, photometric="rgb" if pixels.ndim == 3 else "minisblack", iccprofile=icc)
    return path


def shown_patches(win, want=None):
    """What is painted at the middle of each patch, as (64, 3). Given what the
    patches should be, the worst difference over the patches now in view instead."""
    view = painted(win)
    if want is None:
        return np.array([view[at(win, x, y)] for x, y in centres])
    spots = [(n, at(win, x, y)) for n, (x, y) in enumerate(centres)]
    seen = [(n, view[spot]) for n, spot in spots if 0 <= spot[0] < view.shape[0] and 0 <= spot[1] < view.shape[1]]
    assert len(seen) >= 4, "hardly any of the chart is in view"
    return max(worst(colour, want[n]) for n, colour in seen)


win = _window.window((700, 600))
canvas = win.canvas

# -- the chart, tagged Adobe RGB and Display P3 -----------------------------------------
for name, icc in (("Adobe RGB (1998)", adobe), ("Display P3", p3)):
    store = open_in(win, chart_file(name.split()[0].lower() + ".tif", icc))
    assert store.error is None and store.profile == name, (store.error, store.profile)
    assert canvas.colour is not None and canvas.colour.means == "qt", name
    right = littlecms(icc, chart)
    want = np.array([right[y, x] for x, y in centres])
    raw = np.array([chart[y, x] for x, y in centres])
    assert worst(want, raw) > 60, "the chart should be one the conversion changes a lot"
    assert (store.full == chart).all(), "the picture's own numbers stay as they are in memory"
    canvas.set_zoom(1.0)
    pump()
    shown = shown_patches(win)
    assert worst(shown, want) <= 2, (name, worst(shown, want))
    # A save to sRGB writes the same colours as the screen shows.
    out = tmp("saved.png")
    info = im.export_image(store, out, fmt="png", colour="srgb")
    assert "converted" in info["colour"], info["colour"]
    saved = im.ImageStore.open(out)
    saved.done.wait()
    in_file = np.array([saved.full[y, x] for x, y in centres])
    assert worst(in_file, want) <= 1 and worst(in_file, shown) <= 2, (name, worst(in_file, shown))
    # Fitted, enlarged with hard pixels, and reduced: the same colours at every size.
    for zoom in (2.0, 5.0, 0.6):
        canvas.set_zoom(zoom)
        pump()
        assert shown_patches(win, want) <= 2, (name, zoom)
    # The read-out gives the colour on the screen, and the file's own number after it.
    x, y = centres[27]
    win.on_hover(x, y)
    r, g, b = (int(v) for v in want[27])
    text = win.pixel_label.text()
    assert "in the file: {} {} {}".format(*chart[y, x]) in text, text
    seen = [int(v) for v in text.split("RGB")[1].split("(")[0].split()]
    assert worst(seen, (r, g, b)) <= 2 and worst(seen, shown_patches(win)[27]) <= 1, (text, want[27])
    # The status line says so, and so does the crop panel.
    assert f"{name}, shown as sRGB" in win.msg.text(), win.msg.text()
    # The cached preview holds the picture as shown (it is a JPEG: a few levels of loss).
    cache = im.preview_cache_path(store.path)
    assert wait(lambda: os.path.exists(cache), 15), "no preview was written"
    preview = _window.QtGui.QImage(cache).convertToFormat(_window.QtGui.QImage.Format.Format_RGB888)
    rows = np.frombuffer(preview.constBits(), np.uint8, preview.sizeInBytes()).reshape(preview.height(), -1)
    kept = np.array([rows[y, x * 3:x * 3 + 3] for x, y in centres])
    assert np.abs(kept.astype(int) - want).mean() < 3 and worst(kept, want) <= 12, (name, worst(kept, want))
    assert np.abs(kept.astype(int) - raw).mean() > 8
    print(f"{name}: painted, saved, read out and previewed as sRGB (screen within {worst(shown, want)} of LittleCMS)")
win.crop_action.trigger()
pump()
assert "Display P3 (shown as sRGB)" in win.file_label.text(), win.file_label.text()
win.crop_action.trigger()
pump()

# -- converting moves no pixel ------------------------------------------------------------
# With a conversion that changes nothing (sRGB to sRGB) the converted road must paint
# exactly what the direct road paints: at every zoom, panned by odd amounts, picture
# edges in view or not.
rng = np.random.default_rng(8)
busy = rng.integers(0, 256, (300, 420, 3), np.uint8)
store = open_in(win, chart_file("busy.tif", None, busy))
assert canvas.colour is None
same = _window.QtGui.QColorSpace(_window.QtGui.QColorSpace.NamedColorSpace.SRgb)
nothing = ScreenColour("qt", "sRGB", transform=same.transformationToColorSpace(same))
for zoom, pan in ((None, (0, 0)), (1.0, (0, 0)), (1.0, (37.3, -21.7)), (0.37, (5.5, 3.25)), (0.61, (-80.2, 44.9)),
                  (3.0, (101.6, -57.1)), (7.3, (-300.4, 211.2)), (40.0, (13.7, 9.1))):
    if zoom is None:
        canvas.fit_view()
    else:
        canvas.set_zoom(zoom)
        canvas.pan_by(*pan)
    canvas.colour = None
    direct = painted(win)
    canvas.colour = nothing
    converted = painted(win)
    canvas.colour = None
    assert (direct == converted).all(), (zoom, pan, int((direct != converted).any(2).sum()))
print("the converted road paints every pixel where the direct road does")

# -- which pictures are converted ----------------------------------------------------------
small = np.zeros((64, 96, 3), np.uint8)
small[...] = (200, 100, 50)
for label, icc, grey in (("no profile", None, False), ("sRGB profile", srgb, False),
                         ("a profile cut short", adobe[:200], False),
                         ("a grey profile on a colour picture", gamma18, False)):
    store = open_in(win, chart_file("plain.tif", icc, small))
    assert store.error is None and canvas.colour is None, label
    canvas.set_zoom(1.0)
    pump()
    assert worst(painted(win)[at(win, 48, 32)], (200, 100, 50)) == 0, label
    assert "shown as sRGB" not in win.msg.text(), label
    win.on_hover(48, 32)
    assert win.pixel_label.text().strip().endswith("RGB 200 100 50"), win.pixel_label.text()
print("no profile, sRGB, unusable profiles: painted as they are, as export saves them")

# -- a grey picture with a grey profile ------------------------------------------------------
ramp = np.repeat(np.arange(256, dtype=np.uint8)[None, :], 64, 0)
store = open_in(win, chart_file("grey.tif", gamma18, ramp))
assert store.grey and canvas.colour is not None and canvas.colour.means == "greys", canvas.colour
canvas.set_zoom(1.0)
pump()
view = painted(win)
row, first = at(win, 0, 32)
shown = view[row, first:first + 256]
want = littlecms(gamma18, ramp[:1])[0]
assert worst(shown, want) <= 1 and tuple(shown[100]) == (119, 119, 119), (worst(shown, want), shown[100])
assert tuple(to_srgb(gamma18, 100, "L")) == (119, 119, 119)
win.on_hover(100, 32)
assert "RGB 119 119 119" in win.pixel_label.text() and "in the file: 100 100 100" in win.pixel_label.text()
print("grey profile on a grey picture: painted through the profile (100 -> 119)")

# A grey picture carrying an RGB profile: a save applies it, so the screen does.
store = open_in(win, chart_file("grey_adobe.tif", adobe, ramp))
assert store.grey and canvas.colour is not None and canvas.colour.means == "qt", canvas.colour
canvas.set_zoom(1.0)
pump()
row, first = at(win, 0, 32)
shown = painted(win)[row, first:first + 256]
out = tmp("saved_grey.png")
im.export_image(store, out, fmt="png", colour="srgb")
saved = im.ImageStore.open(out)
saved.done.wait()
assert worst(shown, saved.full[32]) <= 2, worst(shown, saved.full[32])
print("RGB profile on a grey picture: painted as saved")

# -- a profile made of tables: Qt reads the wrong table, so LittleCMS's own is used ---------
prophoto = rgb_profile("ProPhoto", "prophoto", 1.8)
tables = table_profile("Scanner tables", prophoto, adobe)
store = open_in(win, chart_file("tables.tif", tables))
assert store.error is None and canvas.colour is not None and canvas.colour.means == "table", canvas.colour
right = littlecms(tables, chart)
want = np.array([right[y, x] for x, y in centres])
canvas.set_zoom(1.0)
pump()
shown = shown_patches(win)
assert worst(shown, want) <= 1, worst(shown, want)
out = tmp("saved_tables.png")
im.export_image(store, out, fmt="png", colour="srgb")
saved = im.ImageStore.open(out)
saved.done.wait()
assert worst(np.array([saved.full[y, x] for x, y in centres]), shown) <= 2
win.on_hover(*centres[27])
seen = [int(v) for v in win.pixel_label.text().split("RGB")[1].split("(")[0].split()]
assert worst(seen, want[27]) <= 1
print("table-based profile: painted through LittleCMS's table, as saved")

if not SCALED:
    # Once more with a screen pixel two thirds of a window unit.
    again = subprocess.run([sys.executable, os.path.abspath(__file__)], env=dict(os.environ, QT_SCALE_FACTOR="1.5"),
                           stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, timeout=120)
    assert again.returncode == 0, "at 150% scaling:\n" + again.stdout[-3000:]
    print("and all of it again at 150% display scaling")
_window.finish(win)
