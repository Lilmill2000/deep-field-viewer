"""Write the TIFFs of tests/tiff_pages.rs (PHASE6_DESIGN F6, F21): many pages, and what a page can hold.

make_export.py runs it. By itself, with the repository's own environment and
after make.py (which empties the folder):

    .venv\\Scripts\\python.exe native\\dfv_engine\\tests\\fixtures\\make_tiff.py [--out DIR]

The files go into native/target/fixtures/pages/ (or DIR/pages/):

- pages of every kind in one file, in both byte orders and both sizes of TIFF,
  with reduced copies, masks and SubIFDs between them; stacks of hundreds and of
  70,000 pages; chains that go round or leave the file;
- fax (2, 3, 4, 32771), WebP, JPEG 2000 and JPEG XL inside, by strips, tiles and
  in one piece, at the depths they have;
- CIELab (PhotometricInterpretation 8, 9 and 10) of 8 and 16 bits;
- strips taller than 4,096 rows and strips no band is a multiple of, in every
  compression; last strips that hold more rows than the picture;
- strips whose length the file doesn't say, or that are lost, short or changed.

  index.json   of each file: its pages, and of those looked at the size, the
               file with the RGB that is to come of it, how many levels it may
               be off (`near`), its transparency and bits on the rich road with
               the file of those samples, and `by`: the libraries that read the
               samples as they were put in
  odd.json     of each file something is wrong with: its size, what is to be
               said of it (null: nothing), whether it is refused, and the file
               with the RGB all the same (null: as it comes)
  *.rgb        8-bit RGB, rows packed
  *.rich       the rich road's samples, little-endian

What is to come of a file is the picture it was made of, or for lossy data what
imagecodecs makes of each piece. Colours of CIELab are worked out here in
numpy, and Little CMS (Pillow) is asked too.
"""
import argparse
import hashlib
import io
import json
import os
import struct
import sys

import numpy as np

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

import imagecodecs as ic  # noqa: E402
import tifffile  # noqa: E402
from PIL import Image, ImageCms  # noqa: E402

import make_fax  # noqa: E402
from make import DEFAULT_OUT, photo  # noqa: E402

SHORT, LONG, RATIONAL, UNDEFINED, LONG8 = 3, 4, 5, 7, 16
SIZE = {1: 1, 2: 1, SHORT: 2, LONG: 4, RATIONAL: 8, UNDEFINED: 1, LONG8: 8}
FAX = {2: "tiff_ccitt", 3: "group3", 4: "group4", 32771: "tiff_raw_16"}
WEBP, JPEG2000, JPEGXL = (34927, 50001), (33003, 33004, 33005, 34712), (50002, 52546)


# --------------------------------------------------------------------------------------
# A TIFF's bytes
# --------------------------------------------------------------------------------------

def tiff(pages, big=False, be=False, end=0):
    """The file: `pages` are (tags {number: (type, values)}, pieces, SubIFD pages). `end`: the last page's next one."""
    e, out = ">" if be else "<", bytearray()
    out += struct.pack(e + "2sHHHQ", b"MM" if be else b"II", 43, 8, 0, 0) if big else struct.pack(e + "2sHI", b"MM" if be else b"II", 42, 0)

    def values(typ, v):
        if typ in (1, 2, UNDEFINED):
            return bytes(v)
        if typ == RATIONAL:
            return b"".join(struct.pack(e + "II", *x) for x in v)
        return struct.pack(e + {SHORT: "H", LONG: "I", LONG8: "Q"}[typ] * len(v), *v)

    def directory(page):
        """Writes a page: where its directory is, and where the place for the next one's is."""
        tags, pieces, subs = page
        tags = dict(tags)
        if pieces is not None:
            offsets = []
            for p in pieces:
                offsets.append(len(out) if p else 0)
                out.extend(p)
                out.extend(b"\0" * (len(out) & 1))
            tiled, counts, told = 322 in tags, [len(p) for p in pieces], tags.pop(279, None)
            tags[324 if tiled else 273] = (LONG8 if big else LONG, offsets)
            if told is not None:        # (what the file says of its strips' lengths)
                counts = told(counts)
            if counts is not None:
                tags[325 if tiled else 279] = (LONG, counts)
        if subs:
            tags[330] = (LONG8 if big else LONG, [directory(s)[0] for s in subs])
        rows = []
        for tag in sorted(tags):
            typ, v = tags[tag]
            data = values(typ, v)
            if len(data) > (8 if big else 4):
                out.extend(b"\0" * (-len(out) % 8))
                where = len(out)
                out.extend(data)
                data = struct.pack(e + ("Q" if big else "I"), where)
            rows.append(struct.pack(e + ("HHQ" if big else "HHI"), tag, typ, len(values(typ, v)) // SIZE[typ]) + data.ljust(8 if big else 4, b"\0"))
        out.extend(b"\0" * (-len(out) % 8))
        at = len(out)
        out.extend(struct.pack(e + ("Q" if big else "H"), len(rows)) + b"".join(rows))
        out.extend(struct.pack(e + ("Q" if big else "I"), 0))
        return at, len(out) - (8 if big else 4)

    hole = 8 if big else 4
    first = None
    for page in pages:
        at, following = directory(page)
        first = first or at
        out[hole:hole + (8 if big else 4)] = struct.pack(e + ("Q" if big else "I"), at)
        hole = following
    last = end(first, len(out)) if callable(end) else end
    out[hole:hole + (8 if big else 4)] = struct.pack(e + ("Q" if big else "I"), last)
    return bytes(out)


def pieces_of(a, rows=None, tile=None, fill=True):
    """The strips or tiles of `a` (rows, columns, samples)."""
    h, w = a.shape[:2]
    if tile is None:
        rows = rows or h
        return [a[y:y + rows] for y in range(0, h, rows)]
    th, tw = tile
    out = []
    for y in range(0, h, th):
        for x in range(0, w, tw):
            p = a[y:y + th, x:x + tw]
            if fill and p.shape[:2] != (th, tw):
                p = np.pad(p, ((0, th - p.shape[0]), (0, tw - p.shape[1]), (0, 0)), "edge")
            out.append(p)
    return out


def encoded(a, compression, predictor=1, be=False, how=None):
    """A strip's or tile's bytes."""
    how = how or {}
    if compression in WEBP:
        return bytes(ic.webp_encode(np.ascontiguousarray(a), **how))
    if compression in JPEG2000:
        return bytes(ic.jpeg2k_encode(np.ascontiguousarray(a.squeeze()), codecformat="J2K", **how))
    if compression in JPEGXL:
        return bytes(ic.jpegxl_encode(np.ascontiguousarray(a.squeeze(2) if a.shape[2] == 1 else a), **how))
    if a.dtype == bool:
        a = np.packbits(a[:, :, 0], axis=1)[:, :, None]
    if predictor == 2:
        a = np.asarray(ic.delta_encode(np.ascontiguousarray(a), axis=1))
    raw = a.astype(a.dtype.newbyteorder(">" if be else "<"))
    if predictor == 3:
        raw = np.asarray(ic.floatpred_encode(np.ascontiguousarray(raw), axis=1))
    data = np.ascontiguousarray(raw).tobytes()
    if compression == 1:
        return data
    if compression in (8, 32946):
        return bytes(ic.zlib_encode(data, how.get("level", 6)))
    if compression == 5:
        return bytes(ic.lzw_encode(data))
    if compression == 32773:
        row = len(data) // len(a)
        return b"".join(bytes(ic.packbits_encode(data[i:i + row])) for i in range(0, len(data), row))
    if compression in (50000, 34926):
        return bytes(ic.zstd_encode(data, how.get("level", 3)))
    if compression == 34925:
        return bytes(ic.lzma_encode(data, how.get("level", 1)))
    raise ValueError(compression)


def page(a, compression=1, rows=None, tile=None, photometric=None, extra=(), predictor=1, be=False, how=None, tags=None, subs=(), full=None, fill=True, pieces=None):
    """A page of `a`. `full`: rows its last strip has, with noise in those below the picture."""
    a = a.reshape(a.shape[0], a.shape[1], -1)
    h, w, spp = a.shape
    if pieces is None:
        cut = pieces_of(a, rows, tile, fill)
        if full:
            more = np.random.default_rng(5).integers(0, 255, (full - len(cut[-1]), w, spp * a.itemsize), np.uint8).view(a.dtype)
            cut[-1] = np.concatenate([cut[-1], more.reshape(-1, w, spp)])
        pieces = [encoded(p, compression, predictor, be, how) for p in cut]
    bits = 1 if a.dtype == bool else a.itemsize * 8
    photometric = photometric if photometric is not None else 2 if spp - len(extra) == 3 else 1
    out = {256: (LONG, [w]), 257: (LONG, [h]), 258: (SHORT, [bits] * spp), 259: (SHORT, [compression]), 262: (SHORT, [photometric]),
           277: (SHORT, [spp]), 284: (SHORT, [1])}
    if a.dtype.kind in "if":
        out[339] = (SHORT, [{"i": 2, "f": 3}[a.dtype.kind]] * spp)
    if tile:
        out[322], out[323] = (LONG, [tile[1]]), (LONG, [tile[0]])
    else:
        out[278] = (LONG, [rows or h])
    if predictor != 1:
        out[317] = (SHORT, [predictor])
    if extra:
        out[338] = (SHORT, list(extra))
    out.update(tags or {})
    return out, pieces, list(subs)


# --------------------------------------------------------------------------------------
# What is to come of a page
# --------------------------------------------------------------------------------------

class Made:
    """The folder and its index."""

    def __init__(self, out):
        self.out, self.index, self.names, self.odd = out, [], set(), []
        os.makedirs(out, exist_ok=True)

    def raw(self, a, kind):
        data = np.ascontiguousarray(a).tobytes()
        name = f"{hashlib.sha256(data).hexdigest()[:16]}.{kind}"
        if name not in self.names:      # (once for all the files that show it)
            self.names.add(name)
            with open(os.path.join(self.out, name), "wb") as fh:
                fh.write(data)
        return name

    def file(self, name, data, looks, pages=1):
        """`looks`: (page, samples, more) where samples are as `shown` takes them, and more its arguments."""
        path = os.path.join(self.out, name)
        with open(path, "wb") as fh:
            fh.write(data)
        entries = []
        for n, a, more in looks:
            more = dict(more)
            near, directory = more.pop("near", 0), more.pop("directory", n)
            rgb, rich = shown(a, **more) if a is not None else (more["rgb"], more.get("rich"))
            entry = {"page": n, "width": rgb.shape[1], "height": rgb.shape[0], "near": near, "rgb": self.raw(rgb, "rgb"), "rich": None,
                     "by": others(path, directory, a) if a is not None else more.get("by", [])}
            if rich is not None:
                entry["rich"] = {"alpha": rich.shape[2] == 4, "bits": rich.itemsize * 8, "file": self.raw(rich, "rich"), "near": 0 if a is not None else 1}
            entries.append(entry)
        self.index.append({"name": name, "pages": pages, "looks": entries})

    def strange(self, name, made, a, said=None, refused=False, **more):
        """A file something is wrong with; `a`: the samples to be seen all the same, None: whatever comes."""
        with open(os.path.join(self.out, name), "wb") as fh:
            fh.write(tiff([made]))
        rgb = None if a is None else self.raw(shown(a, **more)[0], "rgb")
        self.odd.append({"name": name, "width": made[0][256][1][0], "height": made[0][257][1][0], "said": said, "refused": refused, "rgb": rgb})

    def one(self, name, a, compression=1, near=0, decoded=None, big=False, more=None, **k):
        """A file of one page, which shows `a`, or what `decoded` makes of its pieces."""
        a = a.reshape(a.shape[0], a.shape[1], -1)
        made = page(a, compression, **k)
        if decoded is not None:
            a = again(a, made[1], decoded, k.get("rows"), k.get("tile"))
        photometric = k.get("photometric")
        self.file(name, tiff([made], big, k.get("be", False)), [(0, a, {"extra": k.get("extra", ()), "invert": photometric == 0, "near": near, **(more or {})})])


def again(a, pieces, decode, rows, tile):
    """The picture as another library decodes its pieces."""
    h, w, spp = a.shape
    out = np.zeros_like(a)
    rows, cols = tile or (rows or h, w)
    for i, p in enumerate(pieces):
        y, x = i // -(-w // cols) * rows, i % -(-w // cols) * cols
        got = np.asarray(decode(p)).astype(a.dtype).reshape(-1, min(cols, w - x) if len(pieces) == 1 else cols, spp)[:h - y, :w - x]
        out[y:y + rows, x:x + cols] = got
    return out


def shown(a, extra=(), invert=False):
    """8-bit RGB as the plain road shows these samples, and the rich road's samples if it has more to give."""
    a = a.reshape(a.shape[0], a.shape[1], -1)
    if a.dtype == bool:
        a = (a ^ invert).astype(np.uint8) * 255
        invert = False
    full = 1.0 if a.dtype.kind == "f" else float(np.iinfo(a.dtype).max)
    colours = a.shape[2] - len(extra)
    ink = a[:, :, :colours]
    if invert:
        ink = np.iinfo(a.dtype).max - ink
    ink = np.repeat(ink, 3, axis=2) if colours == 1 else ink
    alpha = next((colours + i for i, e in enumerate(extra) if e in (1, 2)), None)
    if a.dtype.kind == "f":
        eight = np.clip(ink, 0, 1).astype(np.float64) * 255
    else:
        eight = (ink >> 8 if a.itemsize == 2 else ink).astype(np.float64)
    rich = None
    if alpha is not None:
        cover = a[:, :, alpha:alpha + 1]
        share = cover / full
        eight = eight * share + 255 * (1 - share)
        rich = np.dstack([ink, cover])
    elif a.itemsize > 1:
        rich = ink
    if rich is not None and a.dtype.kind == "f":
        rich = rich.astype(np.float32)
    return (eight + (0.5 if alpha is not None or a.dtype.kind == "f" else 0)).astype(np.uint8), rich


def others(path, n, a):
    """The libraries that read the samples of directory `n` as `a` has them."""
    by, a = [], a.squeeze(2) if a.ndim == 3 and a.shape[2] == 1 else a
    try:
        with tifffile.TiffFile(path) as tf:
            if np.array_equal(tf.pages[n].asarray(), a):
                by.append("tifffile")
    except Exception:
        pass
    try:
        with Image.open(path) as im:
            im.seek(n)
            if np.array_equal(np.asarray(im), a):
                by.append("Pillow")
    except Exception:
        pass
    return by


# --------------------------------------------------------------------------------------
# The files
# --------------------------------------------------------------------------------------

def samples(kind, h, w, seed=3):
    """A picture of one kind, as its page's samples, and its ExtraSamples."""
    p = photo(np, h, w, seed)
    ramp = np.clip((np.mgrid[:h, :w][1] * 3 - 40), 0, 255).astype(np.uint8)[:, :, None]
    wide = (p.astype(np.uint16) * 257) ^ np.random.default_rng(seed).integers(0, 256, p.shape, np.uint16)
    deep = np.clip(ramp.astype(np.uint32) * 257, 0, 65535).astype(np.uint16)
    return {"grey": (p[:, :, :1], ()), "rgb": (p, ()), "rgba": (np.dstack([p, ramp]), (2,)), "grey16": (wide[:, :, :1], ()),
            "rgb16": (wide, ()), "rgba16": (np.dstack([wide, deep]), (2,)), "greya": (np.dstack([p[:, :, :1], ramp]), (2,)),
            "float": ((wide / np.float32(65535)).astype(np.float32), ()), "half": ((p / np.float32(255)).astype(np.float16), ()),
            "floata": (np.dstack([wide / np.float32(65535), deep / np.float32(65535)]).astype(np.float32), (2,))}[kind]


def pages(m):
    kinds = [("rgb", 83, 131), ("grey", 40, 77), ("rgb16", 65, 90), ("rgba", 51, 64), ("grey16", 33, 201)]
    for big in (False, True):
        for be in (False, True):
            made, looks, at = [], [], 0
            for n, (kind, h, w) in enumerate(kinds):
                a, extra = samples(kind, h, w, n + 10)
                small = page(a[::2, ::2], 8, be=be, extra=extra, tags={254: (LONG, [1])})
                # A reduced copy before the page, after it, or among its SubIFDs; a mask of it, a reduced one.
                own = page(a, (8, 5, 1, 50000, 32773)[n], rows=16, be=be, extra=extra, subs=[small, small] if n == 2 else ())
                mask = page(a[:, :, 0] > 90, 1, photometric=4, be=be, tags={254: (LONG, [4])})
                if n == 1:
                    made.append(small)
                    at += 1
                made.append(own)
                looks.append((n, a, {"extra": extra, "near": int("a" in kind), "directory": at}))
                at += 1
                if n in (0, 3):
                    made += [small, mask, page(a[::2, ::2, 0] > 90, 1, photometric=4, be=be, tags={254: (LONG, [5])})]
                    at += 3
            m.file(f"kinds_{'big' if big else 'classic'}_{'be' if be else 'le'}.tif", tiff(made, big, be), looks, 5)

    # The old way to say so (SubfileType 2), and a camera's: a small second picture that nothing is said of.
    a = samples("rgb", 480, 640)[0]
    old = page(a[::4, ::4], 8, tags={255: (SHORT, [2])})
    m.file("old_reduced.tif", tiff([page(a, 8, rows=64), old, page(a[:99], 8)]), [(0, a, {}), (1, a[:99], {"directory": 2})], 2)
    m.file("thumbnail.tif", tiff([page(a, 8, rows=64), page(a[::4, ::4], 8)]), [(0, a, {})], 1)
    m.file("only_reduced.tif", tiff([page(a[::4, ::4], 8, tags={254: (LONG, [1])})]), [(0, a[::4, ::4], {})], 1)

    # A pyramid as a cloud-optimised GeoTIFF has it, and as tifffile writes one (SubIFDs).
    a = samples("rgb", 512, 768)[0]
    levels = [page(a[::s, ::s], 8, tile=(128, 128), predictor=2, tags={254: (LONG, [1 if s > 1 else 0])}) for s in (1, 2, 4)]
    m.file("cog.tif", tiff(levels), [(0, a, {})], 1)
    buf = io.BytesIO()
    with tifffile.TiffWriter(buf, bigtiff=True) as tw:
        for k in range(3):
            tw.write(a[k * 8:], subifds=2, tile=(128, 128), photometric="rgb", compression="zlib")
            for s in (2, 4):
                tw.write(a[k * 8::s, ::s], subfiletype=1, tile=(128, 128), photometric="rgb", compression="zlib")
    m.file("pyramid_subifds.tif", buf.getvalue(), [(k, a[k * 8:], {}) for k in (0, 2)], 3)

    # Stacks: a microscope's, and more pages than a classic counter holds.
    stack = np.random.default_rng(8).integers(0, 65536, (300, 24, 31), np.uint16)
    buf = io.BytesIO()
    tifffile.imwrite(buf, stack, ome=True, metadata={"axes": "ZYX"}, photometric="minisblack")
    m.file("ome_300.tif", buf.getvalue(), [(k, stack[k], {}) for k in (0, 1, 150, 299)], 300)
    buf = io.BytesIO()
    tifffile.imwrite(buf, stack[:, :, :], photometric="minisblack", compression="zlib", metadata=None, contiguous=False)
    m.file("stack_300.tif", buf.getvalue(), [(k, stack[k], {}) for k in (0, 299)], 300)
    m.file("stack_70000.tif", many(70_000), [(k, np.full((2, 2, 1), k % 251, np.uint8), {"directory": 0}) for k in (0, 65_534, 65_535, 65_536, 69_999)], 70_000)

    # Chains that go wrong after good pages.
    a, b = samples("rgb", 40, 50)[0], samples("grey", 30, 20)[0]
    good = [page(a, 5), page(b, 8)]
    for name, end in (("goes_round", lambda first, size: first), ("leaves_the_file", lambda first, size: size + 1000), ("into_the_pixels", lambda first, size: 9)):
        m.file(f"{name}.tif", tiff(good, end=end), [(0, a, {}), (1, b, {})], 2)


def many(n):
    """A TIFF of `n` pages of 2 x 2 pixels, each a level of grey."""
    tags = [(256, SHORT, 1, 2), (257, SHORT, 1, 2), (258, SHORT, 1, 8), (259, SHORT, 1, 1), (262, SHORT, 1, 1), (273, LONG, 1, None), (277, SHORT, 1, 1),
            (278, SHORT, 1, 2), (279, LONG, 1, 4)]
    each = 2 + 12 * len(tags) + 4 + 4
    out = bytearray(struct.pack("<2sHI", b"II", 42, 8))
    for k in range(n):
        at = 8 + k * each
        out += struct.pack("<H", len(tags))
        for tag, typ, count, v in tags:
            out += struct.pack("<HHII", tag, typ, count, at + each - 4 if v is None else v)
        out += struct.pack("<I", at + each if k + 1 < n else 0) + bytes([k % 251]) * 4
    return bytes(out)


def fax(m):
    for w, h in ((1728, 220), (203, 77)):
        black = make_fax.text(np, max(w, 60), h, 14)[:h, :w]
        for code, name in FAX.items():
            for options in (0, 1, 4, 5) if code == 3 else (0,):
                for lsb in (False, True):
                    for rows in (None, 16):
                        cut = pieces_of(black[:, :, None], rows)
                        strips = [make_fax.strip_of(np, Image, p[:, :, 0], name, code, options, lsb) for p in cut]
                        tags = {292: (LONG, [options])} if code == 3 else {293: (LONG, [0])} if code == 4 else {}
                        if lsb:
                            tags[266] = (SHORT, [2])
                        # (0 is white, as a fax page says; or 1 is, once.)
                        white = 1 if rows and lsb else 0
                        made = page(black, code, rows, photometric=white, tags=tags, pieces=strips)
                        name_ = f"fax{code}_{options}_{w}{'_lsb' if lsb else ''}{'_strips' if rows else ''}.tif"
                        m.file(name_, tiff([made]), [(0, black, {"invert": white == 0})])
    # Tiles, as engineering drawings have them; and one whose last tiles go past the page.
    black = make_fax.text(np, 700, 600, 20)
    tiles = pieces_of(black[:, :, None], tile=(256, 256))
    strips = [make_fax.strip_of(np, Image, np.ascontiguousarray(p[:, :, 0]), "group4", 4, 0, False) for p in tiles]
    m.file("fax4_tiles.tif", tiff([page(black, 4, tile=(256, 256), photometric=0, tags={293: (LONG, [0])}, pieces=strips)]), [(0, black, {"invert": True})])
    # A scan of many pages, each in one strip.
    scan = [make_fax.text(np, 400, 300, 12 + k % 5) for k in range(12)]
    made = [page(p, 4, photometric=0, pieces=[make_fax.strip_of(np, Image, p, "group4", 4, 0, False)]) for p in scan]
    m.file("fax4_scan.tif", tiff(made), [(k, scan[k], {"invert": True}) for k in (0, 5, 11)], 12)
    # Half of it turned.
    m.file("fax4_turned.tif", tiff([page(scan[0], 4, photometric=0, tags={274: (SHORT, [6])}, pieces=made[0][1])]),
           [(0, None, {"rgb": np.repeat(np.where(np.rot90(scan[0], -1), 0, 255).astype(np.uint8)[:, :, None], 3, axis=2)})])


def pictures(m):
    h, w = 157, 211
    layouts = {"one": {}, "strips": {"rows": 32}, "tiles": {"tile": (64, 48)}}
    for layout, k in layouts.items():
        for kind in ("rgb", "rgba"):
            a, extra = samples(kind, h, w)
            near = int(kind == "rgba")
            m.one(f"webp_{kind}_{layout}.tif", a, 50001, extra=extra, how={"lossless": True}, near=near, decoded=webp_of(a), **k)
            m.one(f"webp_lossy_{kind}_{layout}.tif", a, 34927 if layout == "tiles" else 50001, extra=extra, how={"level": 80}, near=1, decoded=webp_of(a), **k)
        for kind in ("grey", "rgb", "rgba", "grey16", "rgb16", "rgba16"):
            a, extra = samples(kind, h, w)
            code = {"one": 34712, "strips": 33005, "tiles": 33004}[layout]
            how = {"level": 0, "reversible": True}
            if kind == "rgb" and layout == "tiles":
                how["mct"] = False
            m.one(f"jp2_{kind}_{layout}.tif", a, code, extra=extra, how=how, near=int("a" in kind), **k)
        a, extra = samples("rgb", h, w)
        m.one(f"jp2_lossy_{layout}.tif", a, 34712, how={"level": 70}, near=1, decoded=ic.jpeg2k_decode, **k)
        for kind in ("grey", "rgb", "rgba", "grey16", "rgb16", "rgba16", "half", "float", "floata"):
            a, extra = samples(kind, h, w)
            m.one(f"jxl_{kind}_{layout}.tif", a, 52546 if layout == "tiles" else 50002, extra=extra, how={"lossless": True}, near=int("a" in kind or a.dtype.kind == "f"), **k)
        m.one(f"jxl_lossy_{layout}.tif", samples("rgb", h, w)[0], 50002, how={"distance": 1.0}, near=1, decoded=ic.jpegxl_decode, **k)
    # Tiles at the picture's edge that are only as large as what is left of it; both byte orders; a TIFF of 64 bits.
    a = samples("rgb", h, w)[0]
    m.one("jp2_small_tiles.tif", a, 34712, how={"level": 0, "reversible": True}, tile=(64, 48), fill=False)
    m.one("webp_small_tiles.tif", a, 50001, how={"lossless": True}, tile=(64, 48), fill=False, big=True)
    m.one("jxl_small_tiles_be.tif", samples("rgb16", h, w)[0], 50002, how={"lossless": True}, tile=(64, 48), fill=False, be=True)
    # A predictor and a bit order that say nothing to such data.
    m.one("jxl_told_a_predictor.tif", a, 50002, how={"lossless": True}, rows=32, tags={317: (SHORT, [2]), 266: (SHORT, [2])})
    # Luminance and colour differences that the JPEG 2000 data says nothing of (Aperio's 33003), and the
    # same said by the TIFF; and a page that says YCbCr of data that has them undone itself.
    ycc = ycc_of(a)
    back = rgb_of(ycc)
    for name, code, photometric in (("aperio_ycc", 33003, 2), ("aperio_ycc6", 33003, 6), ("jp2_ycc", 34712, 6)):
        made = page(ycc, code, tile=(64, 48), photometric=photometric, how={"level": 0, "reversible": True, "mct": False})
        m.file(f"{name}.tif", tiff([made]), [(0, back, {"near": 1})])
    made = page(a, 34712, tile=(64, 48), photometric=6, how={"level": 0, "reversible": True, "mct": True})
    m.file("jp2_ycc_undone.tif", tiff([made]), [(0, a, {})])


    # JPEG inside of a page of red, green and blue, its tables beside the strips.
    for quality in (75, 95):
        buf = io.BytesIO()
        Image.fromarray(a).save(buf, "TIFF", compression="jpeg", quality=quality)
        with Image.open(io.BytesIO(buf.getvalue())) as im:
            back = np.asarray(im)
        by = ["Pillow"] + (["tifffile"] if np.array_equal(tifffile.imread(io.BytesIO(buf.getvalue())), back) else [])
        m.file(f"jpeg_rgb_{quality}.tif", buf.getvalue(), [(0, None, {"rgb": back, "near": 1, "by": by})])


def webp_of(a):
    """A decoder for the pieces of `a`: WebP leaves an opacity out that is full everywhere."""
    def decode(p):
        got = ic.webp_decode(p)
        return np.dstack([got, np.full(got.shape[:2], 255, np.uint8)]) if got.shape[2] < a.shape[2] else got
    return decode


def ycc_of(a):
    r, g, b = (a[:, :, k].astype(np.float64) for k in range(3))
    y = 0.299 * r + 0.587 * g + 0.114 * b
    return np.clip(np.dstack([y, (b - y) / 1.772 + 128, (r - y) / 1.402 + 128]) + 0.5, 0, 255).astype(np.uint8)


def rgb_of(ycc):
    y, cb, cr = (ycc[:, :, k].astype(np.float64) for k in range(3))
    cb, cr = cb - 128, cr - 128
    return np.clip(np.dstack([y + 1.402 * cr, y - 0.344136 * cb - 0.714136 * cr, y + 1.772 * cb]) + 0.5, 0, 255).astype(np.uint8)


# -- CIELab -----------------------------------------------------------------------------

def lab_rgb(lab, white=(0.3457, 0.3585)):
    """sRGB from 0 to 1 of L*, a* and b* that are shares of `white`, adapted by Bradford's matrix."""
    def xyz(x, y):
        return np.array([x / y, 1.0, (1 - x - y) / y])
    bradford = np.array([[0.8951, 0.2664, -0.1614], [-0.7502, 1.7135, 0.0367], [0.0389, -0.0685, 1.0296]])
    # sRGB's primaries and white, solved for.
    prim = np.array([xyz(0.64, 0.33), xyz(0.30, 0.60), xyz(0.15, 0.06)]).T
    d65 = xyz(0.3127, 0.3290)
    to_xyz = prim * np.linalg.solve(prim, d65)
    from_, to = bradford @ xyz(*white), bradford @ d65
    adapt = np.linalg.inv(bradford) @ np.diag(to / from_) @ bradford
    fy = (lab[..., 0] + 16) / 116
    f = np.stack([fy + lab[..., 1] / 500, fy, fy - lab[..., 2] / 200], -1)
    t = np.where(f > 6 / 29, f**3, 3 * (6 / 29)**2 * (f - 4 / 29)) * xyz(*white)
    lin = np.clip(t @ (np.linalg.inv(to_xyz) @ adapt).T, 0, 1)
    return np.where(lin <= 0.0031308, lin * 12.92, 1.055 * lin ** (1 / 2.4) - 0.055)


def lab(m):
    h, w = 90, 120
    y, x = np.mgrid[:h, :w]
    L = np.clip(5 + 95 * y / (h - 1) + 3 * np.sin(x), 0, 100)
    A, B = 70 * np.sin(x / 19) * np.cos(y / 31), 65 * np.cos(x / 23)
    for photometric in (8, 9, 10):
        for bits in (8, 16):
            most, dt = 2.0**bits - 1, np.dtype(f"u{bits // 8}")
            step = 256.0 if bits == 16 else 1.0
            if photometric == 8:
                s = [L / 100 * most, A * step, B * step]
            elif photometric == 9:
                s = [L / 100 * (65280 if bits == 16 else 255), (A + 128) * step, (B + 128) * step]
            else:
                zero = (128 * step, 96 * step)
                s = [L / 100 * most, A / 170 * most + zero[0], B / 200 * most + zero[1]]
            s = [np.round(v) for v in s]
            a = np.dstack([(v.astype(np.int64) & int(most)).astype(dt) for v in s])
            # What these whole numbers say.
            if photometric == 8:
                back = [s[0] * 100 / most, s[1] / step, s[2] / step]
            elif photometric == 9:
                back = [s[0] * 100 / (65280 if bits == 16 else 255), s[1] / step - 128, s[2] / step - 128]
            else:
                back = [s[0] * 100 / most, (s[1] - zero[0]) * 170 / most, (s[2] - zero[1]) * 200 / most]
            back = np.dstack(back)
            for name, k, more in (("", {}, {}), ("_tiles", {"tile": (32, 48)}, {}), ("_d65", {"rows": 16}, {318: (RATIONAL, [(3127, 10000), (3290, 10000)])})):
                rgb = lab_rgb(back, (0.3127, 0.3290) if more else (0.3457, 0.3585))
                code = {"": 8, "_tiles": 50000, "_d65": 5}[name]
                if photometric == 8 and not name:
                    more = {339: (SHORT, [1, 2, 2])}
                made = page(a, code, photometric=photometric, predictor=2, tags=more, **k)
                deep = np.round(rgb * 65535).astype(np.uint16) if bits == 16 else None
                by = ["Little CMS"] if bits == 8 and name != "_d65" and littlecms(back, rgb) else []
                m.file(f"lab{photometric}_{bits}{name}.tif", tiff([made], be=False), [(0, None, {"rgb": np.floor(rgb * 255 + 0.5).astype(np.uint8), "rich": deep, "near": 1, "by": by})])
            # With an opacity, and L* alone.
            rgb = lab_rgb(back)
            cover = (np.clip(x * 3 - 40, 0, 255) * (257 if bits == 16 else 1)).astype(dt)
            made = page(np.dstack([a, cover]), 8, photometric=photometric, extra=(2,), rows=32)
            share = (cover / most)[:, :, None]
            rich = np.dstack([np.round(rgb * most).astype(dt), cover])
            m.file(f"lab{photometric}_{bits}_alpha.tif", tiff([made]), [(0, None, {"rgb": np.floor((rgb * share + 1 - share) * 255 + 0.5).astype(np.uint8), "rich": rich, "near": 1})])
            grey = lab_rgb(np.dstack([back[:, :, :1], np.zeros((h, w, 2))]))
            made = page(a[:, :, :1], 8, photometric=photometric)
            m.file(f"lab{photometric}_{bits}_grey.tif", tiff([made]), [(0, None, {"rgb": np.floor(grey * 255 + 0.5).astype(np.uint8), "rich": np.round(grey * 65535).astype(np.uint16) if bits == 16 else None, "near": 1})])


def littlecms(back, rgb):
    """Whether Little CMS shows these colours within two levels (its Lab is of D50, and of 8 bits here)."""
    rounded = np.round(back)
    px = np.dstack([np.round(back[:, :, 0] * 2.55), rounded[:, :, 1], rounded[:, :, 2]]).astype(np.int64)
    im = Image.frombytes("LAB", back.shape[1::-1], (px & 255).astype(np.uint8).tobytes())
    made = ImageCms.buildTransform(ImageCms.createProfile("LAB", 5000), ImageCms.createProfile("sRGB"), "LAB", "RGB", 1, 0x0100)  # (no table instead)
    got = np.asarray(ImageCms.applyTransform(im, made)).astype(int)
    exact = lab_rgb(np.dstack([px[:, :, 0] / 2.55, rounded[:, :, 1], rounded[:, :, 2]]))
    off = np.abs(got - np.floor(exact * 255 + 0.5)).max()
    if off > 2:
        print(f"make_tiff.py: Little CMS is {off:.0f} levels away")
    return off <= 2


# -- Tall strips, and strips that hold more -------------------------------------------------

def tall(m):
    codes = {1: "raw", 8: "zlib", 5: "lzw", 50000: "zstd", 34925: "lzma", 32773: "packbits"}
    for code, name in codes.items():
        for kind in ("rgb", "grey", "rgba", "rgb16", "float"):
            for h, w, rows in ((5000, 37, None), (9100, 23, 4500), (1500, 61, 1000), (700, 64, None)):
                a, extra = samples(kind, h, w)
                predictor = 1 if code in (1, 32773) else {"float": 3}.get(kind, 2)
                if code == 1 and rows is None:
                    continue
                k = {"tags": {266: (SHORT, [1])}}
                m.one(f"tall_{name}_{kind}_{h}{'_strips' if rows else ''}.tif", a, code, rows=rows, extra=extra, predictor=predictor, near=int("a" in kind or kind == "float"), **k)
    a = samples("rgb16", 5000, 37)[0]
    m.one("tall_zlib_rgb16_be.tif", a, 8, be=True, predictor=2)
    m.one("tall_zstd_float_be.tif", samples("float", 5000, 37)[0], 50000, be=True, predictor=3, near=1)
    m.one("tall_jxl.tif", samples("rgb", 5000, 37)[0], 50002, how={"lossless": True})
    m.one("tall_jp2_strips.tif", samples("rgb", 1500, 61)[0], 34712, rows=1000, how={"level": 0, "reversible": True})
    m.one("tall_webp.tif", samples("rgb", 5000, 37)[0], 50001, how={"lossless": True})
    # One bit a pixel, white by 1: eight to a byte all the way.
    black = make_fax.halftone(np, 333, 5200)
    m.file("tall_bits_zlib.tif", tiff([page(~black, 8, photometric=1)]), [(0, ~black, {})])
    m.file("tall_fax4.tif", tiff([page(black, 4, photometric=0, pieces=[make_fax.strip_of(np, Image, black, "group4", 4, 0, False)])]), [(0, black, {"invert": True})])
    # Large enough for its strips' own memory to be little: held reduced, and read again (`Store::open_held`).
    h, w = 4300, 700
    y, x = np.mgrid[:h, :w]
    smooth = np.dstack([(x * 7 + y) >> 3, (x ^ y) >> 4, y * 5 >> 5]).astype(np.uint8)
    for code, name in codes.items():
        for rows in (None, 1000):
            if rows or code != 1:
                m.one(f"held_{name}{'_strips' if rows else ''}.tif", smooth, code, rows=rows, predictor=1 if code in (1, 32773) else 2)
    deep = smooth[:, :, :1].astype(np.uint16) * 257 + 3
    m.one("held_zlib_grey16.tif", deep, 8, predictor=2)
    m.one("held_zstd_float.tif", (deep / np.float32(65535)).astype(np.float32), 50000, predictor=3, near=1)
    black = make_fax.halftone(np, 1700, 4200)
    m.file("held_fax4.tif", tiff([page(black, 4, photometric=0, pieces=[make_fax.strip_of(np, Image, black, "group4", 4, 0, False)])]), [(0, black, {"invert": True})])
    strips = [make_fax.strip_of(np, Image, black[i:i + 300], "group3", 3, 0, False) for i in range(0, len(black), 300)]
    m.file("held_fax3_strips.tif", tiff([page(black, 3, rows=300, photometric=0, pieces=strips)]), [(0, black, {"invert": True})])
    m.file("held_bits_zlib.tif", tiff([page(~black, 8, photometric=1)]), [(0, ~black, {})])
    # The last strip as long as the others, with rows of noise below the picture.
    for code in (8, 50000, 5, 32773, 34925):
        for kind in ("rgb", "rgba", "rgb16"):
            a, extra = samples(kind, 150, 91)
            m.one(f"full_last_{codes[code]}_{kind}.tif", a, code, rows=64, full=64, extra=extra, predictor=1 if code == 32773 else 2, near=int("a" in kind))


# -- What is wrong with a file ----------------------------------------------------------------

def odd(m):
    y, x = np.mgrid[:4300, :700]
    grey = ((x * 7 + y) >> 3).astype(np.uint8)
    deep = np.dstack([grey, x ^ y, y * 5 >> 5]).astype(np.uint16) * 200 + 3
    bits = make_fax.halftone(np, 1700, 4200)
    said, lost = "StripByteCounts", "part of the picture is missing or wrong"

    def drawn(a, rows=None):
        return [make_fax.strip_of(np, Image, a[i:i + (rows or len(a))], "group4", 4, 0, False) for i in range(0, len(a), rows or len(a))]

    # The one strip's length is 0, or not there: it goes on to the end.
    for name, told in (("count0", lambda c: [0]), ("no_counts", lambda c: None)):
        tags = {279: told}
        for rows in (4300, 2000):
            for code, kind in ((8, "zlib"), (5, "lzw")):
                m.strange(f"{name}_grey_{kind}_{rows}.tif", page(grey[:rows], code, predictor=2, tags=tags), grey[:rows], said)
        m.strange(f"{name}_rgb16_zlib.tif", page(deep, 8, predictor=2, tags=tags), deep, said)
        m.strange(f"{name}_bits_raw.tif", page(~bits, 1, photometric=1, tags=tags), ~bits, said)
        m.strange(f"{name}_bits_zlib.tif", page(~bits, 8, photometric=1, tags=tags), ~bits, said)
        m.strange(f"{name}_bits_fax4.tif", page(bits, 4, photometric=0, tags=tags, pieces=drawn(bits)), bits, said, invert=True)
    # One of several has a place and no length: lost. One that has neither was left out: black, and nothing to say.
    for rows in (64, 1000):
        tags = {279: lambda c: [c[0], 0] + c[2:]}
        for name, a, k in (("grey", grey, {}), ("rgb16", deep, {}), ("bits", ~bits, {"photometric": 1})):
            hole = a.copy()
            hole[rows:2 * rows] = 0
            made = page(a, 8, rows=rows, **k)
            m.strange(f"lost_{name}_{rows}.tif", (made[0] | tags, made[1], []), hole, lost)
            if name != "bits":
                m.strange(f"left_out_{name}_{rows}.tif", (made[0], [made[1][0], b""] + made[1][2:], []), hole)
        hole = bits.copy()
        hole[rows:2 * rows] = False     # (white, as a sample of 0 is there)
        m.strange(f"lost_fax4_{rows}.tif", page(bits, 4, rows=rows, photometric=0, tags=tags, pieces=drawn(bits, rows)), hole, lost, invert=True)
        # Rows that a strip hasn't got.
        short = grey.copy()
        short[2 * rows - 9:2 * rows] = 0
        made = page(grey, 8, rows=rows)
        made[1][1] = encoded(grey[rows:2 * rows - 9, :, None], 8)
        m.strange(f"short_grey_{rows}.tif", made, short, lost)
        # A fax page with bytes changed on their way.
        strips = drawn(bits, rows)
        bad = bytearray(strips[1])
        bad[len(bad) // 2:len(bad) // 2 + 5] = bytes(b ^ 0x5A for b in bad[len(bad) // 2:len(bad) // 2 + 5])
        m.strange(f"changed_fax4_{rows}.tif", page(bits, 4, rows=rows, photometric=0, pieces=[strips[0], bytes(bad)] + strips[2:]), None, lost)
    # The sum at the end of the zlib data isn't that of the rows.
    for rows in (None, 1000):
        made = page(grey[:3000], 8, rows=rows)
        made[1][0] = made[1][0][:-1] + bytes([made[1][0][-1] ^ 1])
        m.strange(f"wrong_sum{'_strips' if rows else ''}.tif", made, None, refused=True)


def main(argv):
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--out", default=DEFAULT_OUT)
    out = os.path.join(ap.parse_args(argv).out, "pages")
    m = Made(out)
    for make in (pages, fax, pictures, lab, tall, odd):
        make(m)
    with open(os.path.join(out, "index.json"), "w", encoding="utf-8", newline="\n") as fh:
        json.dump(m.index, fh, indent=0)
    with open(os.path.join(out, "odd.json"), "w", encoding="utf-8", newline="\n") as fh:
        json.dump(m.odd, fh, indent=0)
    alone = [e["name"] for e in m.index if not any(k["by"] for k in e["looks"])]
    print(f"{len(m.index)} TIFFs of pages in {out}; no other library reads {len(alone)}: {' '.join(alone)}")


if __name__ == "__main__":
    main(sys.argv[1:])
