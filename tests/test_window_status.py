"""The window around the picture: an image named at start is opened without
waiting for the window, and a failure's message waits for it; the crop panel is
built on first use; the cached preview stands in while a file is being opened;
a damaged file's warning stays in the status line; a save that can't be
stopped part-way says so instead of promising Esc; and every message that
reaches the user starts with a plain line, whatever the engine raised."""
import io
import threading
import zlib

import _window
from _window import app_module, boxes, open_in, painted, pump, settled, wait

from PIL import Image

from _util import formats, im, np, photo, tmp

Qt = _window.QtCore.Qt
plain_words = app_module.plain_words
H, W = 240, 320
pic = photo(H, W, seed=5)


def put(name, blob):
    path = tmp(name)
    with open(path, "wb") as fh:
        fh.write(bytes(blob))
    return path


def encoded(fmt, picture=pic, **kw):
    blob = io.BytesIO()
    Image.fromarray(picture).save(blob, fmt, **kw)
    return blob.getvalue()


good = put("good.png", encoded("PNG"))
other = put("other.tif", encoded("TIFF"))
junk = put("junk.png", b"not a picture at all\n" * 40)
cut = put("cut.png", encoded("PNG")[:int(len(encoded("PNG")) * 0.6)])


def queued_show(win):
    """Show the window the way main() does: from the event loop."""
    queued = Qt.ConnectionType.QueuedConnection
    _window.QtCore.QMetaObject.invokeMethod(win, "show", queued)
    _window.QtCore.QMetaObject.invokeMethod(win, "after_show", queued)


# -- start-up -------------------------------------------------------------------------------
# A picture named on the command line is asked for before the window is shown, and is
# there without anyone touching the window.
win = app_module.Main(good)
assert win.dock is None, "the crop panel should not be built until it is wanted"
assert win.pending_path == good and not win.isVisible()
queued_show(win)
assert wait(lambda: win.isVisible() and win.store is not None and settled(win)), "the picture never arrived"
assert win.store.error is None and (win.store.width, win.store.height) == (W, H)
assert "good.png" in win.windowTitle() and win.msg.text().startswith("Loaded 320 × 240 px"), win.msg.text()
assert win.up and not boxes
win.close()

# A file that can't be opened: its message waits until the window is up, however early
# the failure was known.
win = app_module.Main(junk)
assert wait(lambda: not win.inbox.empty(), 20), "the open never reported back"
pump(0.2)
assert not boxes and not win.up, "the message box came up before the window"
queued_show(win)
assert wait(lambda: bool(boxes), 10)
assert win.up and win.isVisible() and win.pending_path is None and not win.load_bar.isVisible()
first, rest = boxes[0].split("\n", 1)
assert first == "Can't open junk.png:" and rest.startswith("This file isn't a picture this viewer can read"), boxes
boxes.clear()

# -- opening ----------------------------------------------------------------------------------
win.resize(900, 700)
store = open_in(win, good)
assert store.error is None and win.canvas.store is store
# Two files asked for one after the other: the second is the one that stays.
win.open_path(good)
win.open_path(other)
assert wait(lambda: settled(win) and win.store.path == other)
pump(0.2)
assert win.store.path == other and win.store.error is None and "other.tif" in win.windowTitle()
# A file that can't be opened leaves the picture on screen where it was.
open_in(win, junk)
assert win.store.path == other and len(boxes) == 1 and boxes[0].startswith("Can't open junk.png:\n")
assert win.msg.text().startswith("Loaded"), win.msg.text()
boxes.clear()
open_in(win, tmp("never_there.png"))
assert boxes == ["Can't open never_there.png:\nThis file is no longer there. It may have been moved, renamed "
                 "or deleted, or its drive unplugged."], boxes
boxes.clear()
print("start-up and opening: early open, late message box, last file wins, bad file leaves the picture")

# -- the cached preview stands in while the file is being opened ---------------------------------
store = open_in(win, good)
cache = app_module.previews.preview_cache_path(good)
assert cache == im.preview_cache_path(good)
assert wait(lambda: _window.os.path.exists(cache), 15), "no preview was written after the load"
open_in(win, other)
hold = threading.Event()
real_open = im.ImageStore.open
im.ImageStore.open = staticmethod(lambda path, **kw: (hold.wait(20), real_open(path, **kw))[1])
try:
    win.open_path(good)
    assert wait(lambda: win.canvas.waiting is not None, 10), "the cached preview was not shown"
    assert win.pending_path == good and win.store.path == other     # still being opened
    view = painted(win)
    middle = view[view.shape[0] // 2, view.shape[1] // 2].astype(int)
    assert np.abs(middle - pic[H // 2, W // 2]).max() < 12, (middle, pic[H // 2, W // 2])
    assert tuple(view[5, 5]) == (16, 16, 18)        # only the preview: the picture it replaces is gone from view
finally:
    hold.set()
    im.ImageStore.open = real_open
assert wait(lambda: settled(win) and win.store.path == good)
assert win.canvas.waiting is None and win.store.error is None
print("cached preview: shown while the file is still being opened")

# -- the crop panel is built the first time it is wanted ---------------------------------------
assert win.dock is None
win.crop_action.trigger()
pump()
assert win.dock is not None and win.dock.isVisible() and win.canvas.box is not None
assert win.file_label.text().startswith("good.png\n320 × 240 px"), win.file_label.text()
assert win.fmt_box.count() == len(formats.SAVE)
# A format's limit on pixels in all (QOI's) shows in the read-out like a limit on a side.
win.fmt_box.setCurrentIndex(win.fmt_box.findData("qoi"))
win.rb_screen.setChecked(True)
win.sw_edit.setText("20001")
win.sh_edit.setText("20000")
win.on_screen_typed()
assert "Too big for QOI (limit 399,999,999 pixels in all)" in win.res_note.text(), win.res_note.text()
win.fmt_box.setCurrentIndex(win.fmt_box.findData("webp"))
assert "Too big for WebP (limit 16,383 px a side)" in win.res_note.text(), win.res_note.text()
win.sw_edit.setText("1920")
win.sh_edit.setText("1080")
win.on_screen_typed()
print("crop panel: built on first use; both kinds of size limit shown")

# -- a damaged file's warning stays in the status line -------------------------------------------
assert not win.warn_label.isVisible() and win.warn_label.text() == ""
store = open_in(win, cut)
assert store.error is None and store.warning == im.DAMAGED_PART
assert win.warn_label.isVisible() and win.warn_label.text() == f"⚠ cut.png: {im.DAMAGED_PART}", win.warn_label.text()
assert win.warn_label.toolTip() == win.warn_label.text() and not boxes      # in the line, not in a dialog
assert win.canvas.box is not None and win.msg.text() == app_module.CROP_HINT    # the crop tool is on: still there
win.crop_action.trigger()
pump()
assert win.warn_label.isVisible() and win.msg.text() == app_module.VIEW_HINT   # whatever the line says, the warning stays
# The line never holds the window wide open: long texts are cut short with their whole text in the tooltip.
assert win.msg.minimumSizeHint().width() <= 40 and win.warn_label.minimumSizeHint().width() <= 40
store = open_in(win, good)
assert store.warning is None and not win.warn_label.isVisible() and win.warn_label.text() == ""
print("warning: in the status line next to the file's name, gone with the file")

# -- saving: Esc is only promised where it works ----------------------------------------------------
hold = threading.Event()
real_export = im.export_image


def slow_export(source, out, **kw):
    hold.wait(20)
    if kw["cancel"].is_set():
        raise im.Cancelled()
    return real_export(source, out, **kw)


def save_as(name):
    win.ask_save_as = lambda start, filters, chosen: (tmp(name), chosen)
    win.ask_save_options = lambda spec, summary: (90, False)
    win.save_as()


im.export_image = slow_export
try:
    for name, key in (("out.png", "png"), ("out.qoi", "qoi"), ("out.jxl", "jxl")):
        spec = formats.SAVE[key]
        hold.clear()
        save_as(name)
        assert win.busy and win.saving is spec
        text = win.msg.text()
        if spec.can_cancel:
            assert text == f"Saving {name}…  (Esc cancels)", text
        else:
            assert "Esc cancels" not in text and f"{spec.name} is encoded in one go and can't be stopped part-way" in text, text
        win.on_escape()
        text = win.msg.text()
        if spec.can_cancel:
            assert text == "Cancelling…", text
        else:
            assert text.startswith(f"Cancelling…  {spec.name} can't be stopped part-way"), text
        hold.set()
        assert wait(lambda: not win.busy, 20)
        assert win.msg.text() == "Save cancelled." and win.saving is None and not _window.os.path.exists(tmp(name))
    assert not formats.SAVE["qoi"].can_cancel and not formats.SAVE["jxl"].can_cancel and formats.SAVE["png"].can_cancel

    # -- a save that fails: what the user is told ------------------------------------------------
    def failing(error):
        def export(source, out, **kw):
            raise error
        return export

    full_disk = ("unable to call VipsForeignSaveJpegFile\n  wbuffer_write: write failed\n"
                 "  windows error: There is not enough space on the disk.")
    for error, starts in (
            (ValueError("out.jpg can't be replaced: it is open in another program. Close it there, or save "
                        "under another name."), "out.jpg can't be replaced: it is open in another program."),
            (MemoryError(), "There isn't enough free memory to save this."),
            (RuntimeError(full_disk), "The disk is full, so the file couldn't be saved."),
            (OSError(28, "No space left on device"), "The disk is full, so the file couldn't be saved."),
            (KeyError("icc-profile-data"), "The file couldn't be written, so nothing was saved.")):
        im.export_image = failing(error)
        save_as("out.jpg")
        assert wait(lambda: not win.busy and bool(boxes), 20)
        first, rest = boxes.pop().split("\n", 1)
        assert first == "Couldn't save out.jpg:" and rest.startswith(starts), (error, rest)
        assert win.msg.text() == "out.jpg was not saved."
    assert not boxes
finally:
    hold.set()
    im.export_image = real_export
# And a real one, start to finish, through a format that can't be cancelled.
save_as("real.qoi")
assert wait(lambda: not win.busy, 30) and not boxes
assert win.msg.text().startswith("Saved real.qoi  ·  320 × 240 px") and _window.os.path.exists(tmp("real.qoi")), win.msg.text()
print("saving: Esc promised only where it works; failures told in plain words")

# -- a load that fails part-way ---------------------------------------------------------------------
store = open_in(win, good)
store.error = zlib.error("Error -3 while decompressing data: invalid stored block lengths")
win.loading = True
win.tick()
first, rest = boxes.pop().split("\n", 1)
assert first == "Couldn't read good.png:" and rest.startswith("This file couldn't be read all the way through"), rest
assert rest.endswith("(What the reader said: Error -3 while decompressing data: invalid stored block lengths)"), rest
assert win.msg.text() == "Couldn't read good.png."
store.error = None

# -- plain_words: the engine's own sentences pass, nothing else is shown bare --------------------------
engine_says = "JPEG can't hold more than 65,500 px on a side (this is 70,000 x 100). Use TIFF or PNG, or a smaller size."
assert plain_words(ValueError(engine_says), "save") == engine_says
unreadable = formats.Unreadable("This JPEG file can't be opened: it is damaged.", ["libvips: premature end of JPEG image"])
assert plain_words(unreadable, "open") == str(unreadable) and str(unreadable).startswith("This JPEG file can't be opened")
damaged = formats.Damaged("This file is damaged or incomplete.\n(What the reader said: unexpected end of data)")
assert plain_words(damaged, "read") == str(damaged)
gone = FileNotFoundError("This file is no longer there. It may have been moved, renamed or deleted, or its drive unplugged.")
assert plain_words(gone, "open") == str(gone)
for doing in ("open", "read", "save", "start"):
    for raw in (KeyError("strips"), RuntimeError("VipsJpeg: Invalid SOS parameters for sequential JPEG"),
                ValueError("cannot reshape array of size 5 into shape (2,3)"), OSError("broken data stream when reading image file"),
                PermissionError(13, "Permission denied", "C:/pictures/x.tif"), ImportError("DLL load failed while importing _imaging"),
                Exception(), zlib.error("Error -5 while decompressing data: incomplete or truncated stream")):
        text = plain_words(raw, doing)
        first = text.split("\n")[0]
        assert first.endswith(".") and len(first) > 60 and first[0].isupper(), (doing, raw, text)
        said = str(raw.strerror if isinstance(raw, OSError) and raw.errno else raw).strip("'\"") or type(raw).__name__
        assert said.split()[0] in text.split("\n", 1)[1] and said not in first, (doing, raw, text)
    assert plain_words(MemoryError(), doing).startswith(("There isn't enough free memory", "The computer ran out of free memory",
                                                         "There isn't enough"))
long = plain_words(RuntimeError("x" * 5000), "open")
assert len(long) < 700 and long.endswith("…)")
print("messages: a plain first line for everything, the reader's own words after it")
_window.finish(win)
