"""Where the small cached preview of an image is kept.

On its own, with nothing but the standard library, so that the window can
look a preview up and show it before numpy and the rest of the image engine
(imaging.py, which writes the previews) have been imported.
"""

import os

PREVIEW_MAX = 3000          # longest side of the cached preview, px
# What a preview holds. 2: the picture as it is shown, in sRGB (the first kind
# held the file's own numbers, which is wrong for an Adobe RGB or Display P3
# picture). Part of a preview's name, so the old ones are simply never found.
PREVIEW_KIND = 2

CACHE_DIR = os.path.join(os.environ.get("LOCALAPPDATA", os.path.expanduser("~")),
                         "DeepFieldViewer", "previews")


def preview_cache_path(path):
    """The preview file for the image at `path` as it is now: its size and the
    time it was last changed are part of the name. OSError if it can't be looked at."""
    import hashlib
    path = os.path.abspath(path)
    # Windows refuses a path of 260 characters or more unless it carries the
    # \\?\ prefix (formats.long_path does the same; this module stays import-free).
    name = path
    if os.name == "nt" and len(path) >= 200 and not path.startswith(("\\\\?\\", "\\\\.\\")):
        name = "\\\\?\\UNC\\" + path[2:] if path.startswith("\\\\") else "\\\\?\\" + path
    st = os.stat(name)
    key = f"{path}|{st.st_size}|{st.st_mtime_ns}|{PREVIEW_MAX}|{PREVIEW_KIND}"
    return os.path.join(CACHE_DIR, hashlib.sha1(key.encode("utf-8")).hexdigest() + ".jpg")
