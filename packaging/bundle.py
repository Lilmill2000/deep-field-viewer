"""What the packaged app carries, shared by deep_field_viewer.spec (which builds
it) and tests/test_packaging.py (which checks it against the sources).

    python packaging/bundle.py      prints the imagecodecs modules the app needs
                                    and fails if CODECS leaves one out
"""
import os
import re
import sys

ROOT = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))

# The app's own modules. The window imports the engine (imaging, and through it
# formats, native, previews) on a thread, and imaging imports jpeg_parallel
# inside a function, so they are named for PyInstaller as well.
APP_MODULES = ("deep_field_viewer", "imaging", "formats", "native", "jpeg_parallel", "previews")

# imagecodecs loads each codec module lazily by name, so PyInstaller can't see
# which ones are used. Of its 60-odd modules (about 60 MB) these are shipped:
# - what tifffile can reach for TIFF's compressions (it asks imagecodecs by name);
# - what the app's sources call (checked by needed_codecs() below, at build
#   time and by the tests, so a new call can't be left out of the release);
# - _avif (16 MB): libavif decodes on every core, about 10x sooner than libvips
#   (10800 x 7200: 0.3 s against 2.8 s); _cfitsio: Rice-packed FITS tiles.
CODECS = {
    "_shared", "_shared_cython", "_imcd", "_deflate", "_zlib", "_zlibng", "_zstd", "_lzma",
    "_lz4", "_lerc", "_pixarlog", "_jpeg", "_jpeg8", "_ljpeg", "_jpegsof3", "_jpegls",
    "_jpeg2k", "_jpegxl", "_jpegxr", "_png", "_apng", "_spng", "_webp", "_gif", "_qoi",
    "_bmp", "_tga", "_bcn", "_dds", "_exr", "_rgbe", "_pcx", "_wic", "_avif", "_cfitsio",
}

APP_SOURCES = [name + ".py" for name in APP_MODULES]
_CALL = re.compile(r"\b(?:imagecodecs|codecs)\.([a-z][a-z0-9]*_(?:decode|encode|info|check))\b")
_NAMED = re.compile(r"(?:_codec_header\(\s*\w+\s*,|_read_codec\()\s*\"([a-z0-9]+)\"")


def codec_wanted(name):
    """name: a module's last part, e.g. '_avif'. Non-codec modules are always kept."""
    return not name.startswith("_") or name.startswith("__") or name in CODECS


def _table():
    """imagecodecs' own map of function -> module (private, but the only one there is)."""
    import imagecodecs.imagecodecs as ic
    attributes, aliases = getattr(ic, "_ATTRIBUTES", None), getattr(ic, "_ALIASES", {})
    if not isinstance(attributes, dict):
        raise SystemExit("imagecodecs no longer has _ATTRIBUTES: update packaging/bundle.py "
                         "to find which module each codec function lives in")
    return attributes, aliases


def used_functions(root=ROOT):
    """Every imagecodecs function the app's sources can call: written out
    (imagecodecs.x_decode, codecs.x_encode), or reached by name through
    formats.READERS ("codec" readers call <name>_decode and <name>_info),
    formats._read_codec("<name>", ...) and _codec_header(imagecodecs, "<name>", ...)."""
    attributes, aliases = _table()
    found = set()
    for name in APP_SOURCES:
        with open(os.path.join(root, name), encoding="utf-8") as fh:
            text = fh.read()
        found |= set(_CALL.findall(text))
        for codec in _NAMED.findall(text):
            found |= {codec + "_decode", codec + "_info"}
    sys.path.insert(0, root)
    try:
        import formats
    finally:
        sys.path.remove(root)
    for kind, readers in formats.READERS.items():
        if "codec" in readers:
            found |= {kind + "_decode", kind + "_info"}
    return {fn for fn in found if aliases.get(fn, fn) in attributes}


def needed_codecs(root=ROOT):
    """{function: module} for every function in used_functions(); module '' is
    imagecodecs' own Python module, always shipped."""
    attributes, aliases = _table()
    return {fn: attributes[aliases.get(fn, fn)] or "" for fn in sorted(used_functions(root))}


def missing_codecs(root=ROOT):
    """Functions the app calls whose module CODECS leaves out: {function: module}."""
    return {fn: mod for fn, mod in needed_codecs(root).items() if mod and not codec_wanted(mod)}


def control_characters(path):
    """Byte offsets of control characters (other than tab, CR and LF) in a text
    file: a sign of a backslash sequence turned into a control code on the way."""
    with open(path, "rb") as fh:
        data = fh.read()
    return [i for i, c in enumerate(data) if c < 32 and c not in (9, 10, 13)]


if __name__ == "__main__":
    for fn, mod in needed_codecs().items():
        print(f"{fn:<20} {mod or '(imagecodecs itself)'}")
    gone = missing_codecs()
    if gone:
        sys.exit("Left out of CODECS: " + ", ".join(f"{fn} ({mod})" for fn, mod in gone.items()))
    print("CODECS covers every codec the app calls")
