"""Paths of 260 characters or more.

Windows refuses them to a program that isn't marked long-path aware, and to
every program on a PC where long paths are not switched on (the default).
This PC may well have them switched on, so the real test runs in a child
process that tells Windows it is NOT long-path aware (the flag Windows looks
at, in the process's own environment block): there, as on a stock PC, an
ordinary open() of a long path fails, and the engine must still open every
main format from such a folder and save every format into it, with the paths
the user sees left as they are (no \\\\?\\ prefix in store.path or messages).

    python tests/test_long_paths.py           the whole test
    python tests/test_long_paths.py --child   (the part run in the child process)
"""
import ctypes
import os
import shutil
import subprocess
import sys

from _util import REPO, TMP, formats, im, np, photo, tmp

HERE = os.path.dirname(os.path.abspath(__file__))
PREFIX = "\\\\?\\"


def not_long_path_aware():
    """Make this process one that Windows refuses long paths to: clear
    IsLongPathAwareProcess (bit 7 of byte 3 of the process environment block)."""
    ntdll = ctypes.WinDLL("ntdll")
    ntdll.RtlGetCurrentPeb.restype = ctypes.c_void_p
    ntdll.RtlAreLongPathsEnabled.restype = ctypes.c_ubyte
    flags = ctypes.c_ubyte.from_address(ntdll.RtlGetCurrentPeb() + 3)
    flags.value &= 0x7F
    assert ntdll.RtlAreLongPathsEnabled() == 0


def same(a, b, lossless):
    if a.shape != b.shape:
        return False
    diff = np.abs(a.astype(np.int16) - b.astype(np.int16))
    return diff.max() == 0 if lossless else diff.mean() < 6


# -- the helper itself ------------------------------------------------------------------------

def helper():
    short = os.path.join(TMP, "a.png")
    assert im.long_path(short) == os.path.abspath(short) and not im.long_path(short).startswith(PREFIX)
    long_name = os.path.join(TMP, "d" * 120, "e" * 120, "f.png")
    assert im.long_path(long_name) == PREFIX + long_name
    assert im.long_path(long_name.replace("\\", "/")) == PREFIX + long_name   # a prefixed name is taken literally: no /
    assert im.long_path(os.path.join(TMP, "d" * 120, "x", "..", "e" * 120, "f.png")) == PREFIX + long_name
    assert im.long_path(PREFIX + long_name) == PREFIX + long_name                # already prefixed: as it is
    unc = "\\\\server\\share\\" + "g" * 250 + ".tif"
    assert im.long_path(unc) == PREFIX + "UNC\\server\\share\\" + "g" * 250 + ".tif"
    assert formats.short_path(im.long_path(unc)) == unc and formats.short_path(PREFIX + long_name) == long_name
    assert im.long_path(long_name.encode()) == PREFIX + long_name
    # A store keeps the name as the user knows it, and opens the file by the long one.
    store = im.ImageStore(PREFIX + long_name)
    assert store.path == long_name and store.file == PREFIX + long_name
    print("long_path: \\\\?\\ (and \\\\?\\UNC\\) from 200 characters on, absolute and normalised; "
          "store.path stays unprefixed")


# -- files of every main kind, made in a short folder ------------------------------------------

def samples(folder):
    """{name: (pixels expected, lossless?)} written into `folder`."""
    import pyvips
    import tifffile
    from PIL import Image
    pic = photo(200, 300, seed=3)
    made = {}
    src = os.path.join(folder, "source.png")
    formats.write_png(src, pic)                                      # this app's own parallel PNG
    made["source.png"] = (pic, True)
    store = im.ImageStore.open(src)
    assert store.done.wait(30) and store.error is None
    for key, spec in formats.SAVE.items():
        if key in ("pdf", "ico", "png"):
            continue                                                # (not read back / made above)
        name = f"saved_{key}{spec.ext}"
        im.export_image(store, os.path.join(folder, name), fmt=key, lossless=True, quality=95)
        made[name] = (pic, key in ("tiff", "bmp", "tga", "qoi", "ppm", "fits", "jxl", "jp2", "webp", "avif"))
    made.pop("saved_gif.gif")                                       # 256 colours: opened, not compared
    made["saved_gif.gif"] = (None, False)
    Image.fromarray(pic).save(os.path.join(folder, "pillow.png"))   # any other PNG (dfv_core or libvips)
    made["pillow.png"] = (pic, True)
    tifffile.imwrite(os.path.join(folder, "raw.tif"), pic, photometric="rgb")   # memory-mapped TIFF
    made["raw.tif"] = (pic, True)
    tifffile.imwrite(os.path.join(folder, "strips.tif"), pic, photometric="rgb", compression="zlib",
                     rowsperstrip=37)
    made["strips.tif"] = (pic, True)
    # Stored a quarter turn anticlockwise; orientation 6 says to turn it clockwise to show it.
    turned = pyvips.Image.new_from_memory(np.ascontiguousarray(np.rot90(pic, 1)),
                                          200, 300, 3, "uchar").copy(interpretation="srgb")
    turned = turned.copy()
    turned.set_type(pyvips.GValue.gint_type, "orientation", 6)
    turned.jpegsave(os.path.join(folder, "sideways.jpg"), Q=95)    # libvips' road, turned upright in bands
    made["sideways.jpg"] = (pic, False)
    with open(os.path.join(folder, "drawing.svg"), "w") as fh:
        fh.write('<svg xmlns="http://www.w3.org/2000/svg" width="300" height="200">'
                 '<rect width="300" height="200" fill="#c03020"/></svg>')
    made["drawing.svg"] = (None, False)
    return made


# -- in a process Windows refuses long paths to -------------------------------------------------

def child(short_folder):
    import pickle
    with open(os.path.join(short_folder, "made.pickle"), "rb") as fh:
        made = pickle.load(fh)
    not_long_path_aware()
    deep = os.path.join(TMP, "deep " + "x" * 90, "folder " + "y" * 90, "pictures " + "z" * 60)
    assert len(deep) > 260
    os.makedirs(PREFIX + deep)
    # Windows now behaves as on a stock PC: a plain long name is refused.
    probe = os.path.join(deep, "probe.txt")
    try:
        open(probe, "w").close()
        raise AssertionError("this process can still use long paths: the test would prove nothing")
    except FileNotFoundError:
        pass
    for name in made:
        shutil.copy(os.path.join(short_folder, name), PREFIX + os.path.join(deep, name))

    opened = {}
    for name, (want, lossless) in made.items():
        path = os.path.join(deep, name)
        store = im.ImageStore.open(path)
        assert store.done.wait(60), name
        assert store.error is None, f"{name}: {store.error}"
        assert store.path == path and PREFIX not in store.path, store.path
        if want is not None:
            assert same(store.levels[0], want, lossless), f"{name} ({store.how}): wrong pixels"
        opened[name] = store
        print(f"  opened {len(path)}-character path: {name:18} {store.how}")
    print(f"opened {len(made)} files from a {len(deep)}-character folder in a process without long paths")

    store = opened["source.png"]
    for key, spec in formats.SAVE.items():
        out = os.path.join(deep, f"out {key}{spec.ext}")
        info = im.export_image(store, out, fmt=key)
        assert info["path"] == out and os.path.getsize(PREFIX + out) == info["bytes"] > 0, key
    # Resampled and turned (dfv_core.dll or libvips), streamed from a long source path, and
    # a name so long that only its ".part" companion is over the limit.
    im.export_image(store, os.path.join(deep, "smaller.jpg"), out_size=(150, 100), fmt="jpeg")
    im.export_image(store, os.path.join(deep, "turned.png"), box=(150, 100, 120, 80), angle=12.5, fmt="png")
    im.export_image(os.path.join(deep, "strips.tif"), os.path.join(deep, "streamed.tif"), fmt="tiff",
                    out_size=(150, 100))
    edge = os.path.join(TMP, "n" * (255 - len(TMP) - 1 - 4) + ".png")
    assert len(edge) == 255 and len(edge + ".part") == 260
    im.export_image(store, edge, fmt="png")
    assert os.path.exists(PREFIX + edge)
    left = [n for n in os.listdir(PREFIX + deep) if n.endswith((".part", ".v"))]
    assert not left, left
    again = im.ImageStore.open(os.path.join(deep, "out png.png"))
    assert again.done.wait(30) and again.error is None and (again.levels[0] == store.levels[0]).all()
    print(f"saved {len(formats.SAVE)} formats, a resized, a turned and a streamed copy into it, "
          f"and a {len(edge)}-character name")

    # The preview cache key and a refusal in plain words, with the name as the user knows it.
    assert im.preview_cache_path(os.path.join(deep, "raw.tif")).endswith(".jpg")
    try:
        im.ImageStore.open(os.path.join(deep, "missing.png"))
        raise AssertionError("a missing file opened")
    except FileNotFoundError as exc:
        assert "no longer there" in str(exc) and PREFIX not in str(exc), exc
    with open(PREFIX + os.path.join(deep, "junk.png"), "wb") as fh:
        fh.write(b"not a picture at all " * 50)
    try:
        im.ImageStore.open(os.path.join(deep, "junk.png"))
        raise AssertionError("junk opened")
    except ValueError as exc:
        assert PREFIX not in str(exc) and deep not in str(exc), exc
    print("refusals name no path; the preview cache works for long names")


if __name__ == "__main__":
    if sys.argv[1:2] == ["--child"]:
        child(sys.argv[2])
        sys.exit(0)
    helper()
    import pickle
    short = tmp("made")
    os.makedirs(short)
    made = samples(short)
    with open(os.path.join(short, "made.pickle"), "wb") as fh:
        pickle.dump(made, fh)
    run = subprocess.run([sys.executable, os.path.abspath(__file__), "--child", short],
                         env=dict(os.environ, DFV_ENGINE=REPO), stdout=subprocess.PIPE,
                         stderr=subprocess.STDOUT, text=True, encoding="utf-8", errors="replace", timeout=240)
    print(run.stdout.rstrip())
    assert run.returncode == 0, "the engine failed on long paths (see above)"
    print("ok")
