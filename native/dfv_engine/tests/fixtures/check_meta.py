"""Have other readers read the metadata that the engine corrected (P6-M1):
Pillow, tifffile, libvips, OpenCV and Python's XML parser.

    cargo test --release -p dfv_engine --test meta        (writes the blocks and files)
    .venv\\Scripts\\python.exe native\\dfv_engine\\tests\\fixtures\\check_meta.py

What native/target/meta holds is compared with what went in: every tag that is
to stay is equal, those that are to go are gone, and no file that was to lose
its place holds the coordinates, in any form. The cameras' own files are read
from dfv-bench-data (or DFV_BENCH_DATA), where that is, by tifffile and Pillow.
"""
import collections
import glob
import io
import logging
import os
import struct
import xml.etree.ElementTree as ET

import cv2
import numpy as np
import pyvips
import tifffile
from PIL import Image, IptcImagePlugin

logging.getLogger("tifffile").setLevel(logging.CRITICAL)  # (a block has no picture)
HERE = os.path.dirname(os.path.abspath(__file__))
FILES = os.path.join(HERE, "..", "..", "..", "target", "meta")
DATA = os.environ.get("DFV_BENCH_DATA") or os.path.join(HERE, "..", "..", "..", "..", "..", "dfv-bench-data")
EXIF, GPS, INTEROP, NOTE = 0x8769, 0x8825, 0xA005, 0x927C
SIZES = {0x100: 0, 0x101: 1, 0xA002: 0, 0xA003: 1, 0x1001: 0, 0x1002: 1}
# How the source's samples are stored (TIFF 6, TIFF/EP, DNG), by this script's own list.
STORAGE = {0xFE, 0xFF, *range(0x102, 0x107), 0x10A, 0x111, 0x115, 0x116, 0x117, 0x11C, 0x13D, *range(0x140, 0x14B), 0x152, 0x153, 0x15B, 0x201, 0x202,
           0x211, 0x212, 0x214, 0x2BC, 0x828D, 0x828E, 0x83BB, 0x8649, 0x8773, 0x9216, 0xA302, 0xC612, 0xC613, 0xC621, 0xC622, 0xC623, 0xC624, 0xC627,
           0xC628, 0xC65A, 0xC65B, 0xC6F3, 0xC6F8, 0xC714, 0xC740, 0xC741, 0xC74E}
# What describes the picture, in IFD0 of a file.
DESCRIBE = {0x10D, 0x10E, 0x10F, 0x110, 0x131, 0x132, 0x13B, 0x8298, 0x9C9B, 0x9C9C, 0x9C9D, 0x9C9E, 0x9C9F, 0x9003, 0x829A, 0x829D, 0x8827, 0x920A,
            0xC614, 0xC62F}
TRACES = [t for v in (581234, 563412) for t in (struct.pack("<I", v), struct.pack(">I", v))]
TRACES += [t.encode() for t in ("35,8.96", "90,2.93", "35.1494", "90.0489", "Memphis", "MEMPHIS", "Tennessee", "United States", "Beale")]

Tags = collections.namedtuple("Tags", "main exif gps interop")


def plain(value):
    """Comparable, whatever numbers' classes and NaN it is made of."""
    if isinstance(value, (tuple, list)):
        return tuple(plain(v) for v in value)
    if isinstance(value, np.ndarray):
        return plain(value.tolist())
    if isinstance(value, dict):
        return {k: plain(v) for k, v in value.items()}
    return str(value) if not isinstance(value, bytes) else value


def pillow(block):
    e = Image.Exif()
    e.load(b"Exif\0\0" + block)
    main = {k: plain(v) for k, v in e.items() if k not in (EXIF, GPS)}
    inner = {k: plain(v) for k, v in e.get_ifd(EXIF).items()}
    # (It takes the interoperability directory in the EXIF one for its value.)
    interop = {k: v for k, v in inner.pop(INTEROP, {}).items()} if isinstance(inner.get(INTEROP), dict) else {k: plain(v) for k, v in e.get_ifd(INTEROP).items()}
    inner.pop(INTEROP, None)
    return Tags(main, inner, {k: plain(v) for k, v in e.get_ifd(GPS).items()}, interop)


def by_tifffile(file):
    """Raw values of the first directory and those it leads to."""
    with tifffile.TiffFile(file) as t:
        page = t.pages[0]
        fh, order = t.filehandle, t.tiff
        out = {}
        starts = [("main", page.offset)]
        for name, code in (("exif", EXIF), ("gps", GPS)):
            if code in page.tags:
                tag = page.tags[code]
                fh.seek(tag.offset + (12 if t.is_bigtiff else 8))
                starts.append((name, struct.unpack(t.byteorder + "I", fh.read(4))[0]))
        for name, at in starts:
            fh.seek(at)
            n = struct.unpack(t.byteorder + order.tagnoformat[-1], fh.read(order.tagnosize))[0]
            data = fh.read(n * order.tagsize)
            tags = {}
            for i in range(n):
                head = data[i * order.tagsize:(i + 1) * order.tagsize]
                try:
                    tag = tifffile.TiffTag.fromfile(t, offset=at + order.tagnosize + i * order.tagsize, header=head)
                except (tifffile.TiffFileError, ValueError):
                    continue
                size = tag.count * {1: 1, 2: 1, 3: 2, 4: 4, 5: 8, 6: 1, 7: 1, 8: 2, 9: 4, 10: 8, 11: 4, 12: 8, 129: 1}.get(int(tag.dtype), 0)
                fh.seek(tag.valueoffset)
                tags.setdefault(tag.code, (int(tag.dtype), tag.count, fh.read(size)))
            out[name] = tags
        note = out.get("exif", {}).get(NOTE)
        return Tags(out["main"], out.get("exif", {}), out.get("gps", {}), {}), t.byteorder, note


def canon(path):
    """A CR3's four directories, each a TIFF of its own; the maker's note is the third."""
    with open(path, "rb") as f:
        data = f.read(1 << 20)
    part = []
    for name in (b"CMT1", b"CMT2", b"CMT3", b"CMT4"):
        at = data.index(name)
        part.append(data[at + 4:at - 4 + struct.unpack(">I", data[at - 4:at])[0]])
    (main, order, _), (exif, _, _), (gps, _, _) = (by_tifffile(io.BytesIO(part[i])) for i in (0, 1, 3))
    note = part[2][8:]
    return Tags(main.main, {**exif.main, NOTE: (7, len(note), note)}, gps.main, {}), order, None


def turned(value, order):
    """A raw value as one order has it, in little-endian."""
    typ, count, data = value
    n = {3: 2, 8: 2, 4: 4, 9: 4, 5: 4, 10: 4, 11: 4, 12: 8}.get(typ, 1)
    if order == ">" and n > 1:
        data = b"".join(data[i:i + n][::-1] for i in range(0, len(data), n))
    return typ, count, data


def same(before, after, size, nowhere=False, where=""):
    """The tags of `after` are those of `before` that are to stay."""
    for name, b, a in zip(Tags._fields, before, after):
        if name == "gps" and nowhere:
            assert not a, (where, a)
            continue
        for tag, value in b.items():
            if tag in (EXIF, GPS, INTEROP):
                continue
            if tag in STORAGE and name in ("main", "exif"):
                assert tag not in a, (where, name, hex(tag))
            elif tag in SIZES and name != "gps":
                assert int(a[tag]) == size[SIZES[tag]], (where, name, hex(tag), a[tag])
            elif tag in (0x112, 0x213) and name == "main":
                assert int(a[tag]) == 1, (where, hex(tag), a[tag])
            elif nowhere and tag in (NOTE, 0xFDE8, 0xFDE9):
                assert tag not in a, (where, name, hex(tag))
            else:
                assert a.get(tag) == value, (where, name, hex(tag), a.get(tag), value)
        assert not set(a) - set(b), (where, name, [hex(t) for t in set(a) - set(b)])


def read(name):
    with open(os.path.join(FILES, name), "rb") as f:
        return f.read()


def nothing_of_the_place(data, where):
    left = [t for t in TRACES if t in data]
    assert not left, (where, left)


def cameras():
    names = [os.path.basename(p)[:-12] for p in sorted(glob.glob(os.path.join(FILES, "*.before.exif")))]
    assert len(names) == 6, names
    tags = 0
    for name in names:
        before, saved, nowhere = (read(f"{name}.{k}.exif") for k in ("before", "saved", "nowhere"))
        b = pillow(before)
        assert b.gps and b.interop and len(b.exif) > 15, name
        same(b, pillow(saved), (3000, 2000), where=name)
        same(b, pillow(nowhere), (3000, 2000), nowhere=True, where=name)
        nothing_of_the_place(nowhere, name)
        raw = [by_tifffile(io.BytesIO(d)) for d in (before, saved)]
        stays = [t for t in raw[0][0].exif if t not in STORAGE and t not in SIZES and t != INTEROP]
        for t in stays:
            assert raw[0][0].exif[t] == raw[1][0].exif[t], (name, hex(t))
        assert raw[0][0].gps == raw[1][0].gps
        tags += len(b.main) + len(b.exif) + len(b.gps) + len(b.interop)

        # Whole files, as M2 is to write them, by whoever reads them.
        for end in ("jpg", "png", "webp"):
            path = os.path.join(FILES, f"{name}.{end}")
            with Image.open(path) as im:
                im.load()
                got = pillow(im.info["exif"].removeprefix(b"Exif\0\0"))
                xmp = im.info.get("xmp") or im.info.get("XML:com.adobe.xmp", "").encode()
                assert b"An Artist" in xmp, path
                if end == "jpg":
                    assert IptcImagePlugin.getiptcinfo(im)[(2, 5)] == b"A bridge"
                    assert im.getexif()[0x112] == 1 and abs(im.info["dpi"][0] - 300) < 0.01, im.info["dpi"]
            assert got.main[0x10F] == b.main[0x10F] and got.exif[NOTE] == b.exif[NOTE] and got.gps == b.gps, path
            v = pyvips.Image.new_from_file(path)
            assert v.get("exif-ifd0-Orientation").startswith("1 "), path
            assert v.get("exif-ifd3-GPSLatitude").startswith("35/1 8/1 581234/10000"), path
            assert b"An Artist" in bytes(v.get("xmp-data")), path
            assert cv2.imread(path) is not None
        for end in ("tif", "big.tif"):
            path = os.path.join(FILES, f"{name}.{end}")
            got, order, note = by_tifffile(path)
            assert order == "<"
            for d in ("exif", "gps"):
                for t, v in getattr(raw[0][0], d).items():
                    if t in STORAGE or t in SIZES or t in (INTEROP,):
                        continue
                    assert getattr(got, d)[t] == turned(v, raw[0][1]), (path, d, hex(t))
            with Image.open(path) as im:
                assert im.size == (4, 2) and im.tag_v2[0x10F] == b.main[0x10F]
                e = im.getexif()
                assert e.get_ifd(EXIF)[0x9003] == "2026:06:01 20:15:30" and e.get_ifd(GPS)[1] == "N", path
                assert e.get_ifd(EXIF)[NOTE] == b.exif[NOTE], path
                im.load()
            v = pyvips.Image.new_from_file(path)
            assert v.width == 4 and b"An Artist" in bytes(v.get("xmp-data")) and b"A bridge" in bytes(v.get("iptc-data")), path
    print(f"six cameras: {tags} tags, by Pillow and tifffile; 30 files, by Pillow, libvips, OpenCV and tifffile")


def properties(data):
    """A packet's properties, by Python's own XML parser."""
    rdf = "{http://www.w3.org/1999/02/22-rdf-syntax-ns#}"
    root = ET.fromstring(data)
    out = {}
    for node in root.iter(rdf + "RDF"):
        for d in node:
            out.update({k: v for k, v in d.attrib.items() if not k.startswith(rdf)})
            for p in d:
                p.tail = None
                out[p.tag] = (p.text or "").strip() if not len(p) else ET.tostring(p)
    return out


def packets():
    b, s, n = (properties(read(f"packet.{k}.xmp")) for k in ("before", "saved", "nowhere"))
    tiff, exif = "{http://ns.adobe.com/tiff/1.0/}", "{http://ns.adobe.com/exif/1.0/}"
    want = {k: v for k, v in b.items() if "camera-raw" not in k and "Thumbnails" not in k and "BitsPerSample" not in k}
    want.update({tiff + "Orientation": "1", tiff + "ImageWidth": "3000", tiff + "ImageLength": "2000", exif + "PixelXDimension": "3000", exif + "PixelYDimension": "2000"})
    assert s == want, set(s.items()) ^ set(want.items())
    gone = {k for k in want if k not in n}
    names = {k.split("}")[1] for k in gone}
    assert names == {"GPSLatitude", "GPSLongitude", "GPSTimeStamp", "AbsoluteAltitude", "City", "State", "Location", "CountryCode", "LocationShown"}, names
    assert all(v == want[k] for k, v in n.items() if not k.endswith("ArtworkOrObject")), n
    nothing_of_the_place(read("packet.nowhere.xmp"), "packet")
    joined = properties(read("joined.xmp"))
    assert len(joined["{http://example.com/more/}Story"]) > 8000 and joined["{http://example.com/more/}Kept"] == "yes"
    print(f"XMP: {len(b)} properties before, {len(s)} saved, {len(n)} without the place")


def real():
    done = 0
    for path in sorted(glob.glob(os.path.join(FILES, "real.*.found.exif"))):
        name = os.path.basename(path)[5:-11]
        found, saved, nowhere, jpeg = (read(f"real.{name}.{k}.exif") for k in ("found", "saved", "nowhere", "jpeg"))
        f, s, n, j = map(pillow, (found, saved, nowhere, jpeg))
        assert not n.gps and NOTE not in n.exif, name
        assert not s.gps or s.gps == f.gps, name
        for d in ("exif", "interop"):
            for tag, v in getattr(s, d).items():
                assert tag in SIZES or tag == 0xEA1D or getattr(f, d)[tag] == v, (name, d, hex(tag))
        assert all(s.exif.get(t) == v or t == 0xEA1D for t, v in j.exif.items()), name
        source = next((p for d in ("raw", "corpus", "heic10") for p in [os.path.join(DATA, d, name)] if os.path.isfile(p)), None)
        said = ""
        if source and os.path.splitext(source)[1].lower() in (".cr2", ".nef", ".arw", ".dng", ".pef", ".orf", ".cr3"):
            # The file itself, by tifffile's reading of its directories.
            own, order, _ = canon(source) if source.endswith(".cr3") else by_tifffile(source)
            got, _, _ = by_tifffile(io.BytesIO(saved))
            for d in ("exif", "gps"):
                for t, v in getattr(own, d).items():
                    if t in STORAGE or t in SIZES or t in (INTEROP, 0xEA1D) or (t == NOTE and v[1] > 1 << 20):
                        continue
                    assert getattr(got, d).get(t) == v, (name, d, hex(t))
            kept = [t for t in own.main if t in DESCRIBE]
            assert all(got.main[t] == own.main[t] for t in kept), name
            assert not any(t in got.main for t in own.main if t in STORAGE), name
            said = f"{len(kept)} + {len(own.exif)} + {len(own.gps)} tags as in the file"
        elif source and source.endswith((".raf", ".rw2")):
            # The camera's JPEG inside, by Pillow.
            with open(source, "rb") as fh:
                data = fh.read(20 << 20)
            with Image.open(io.BytesIO(data[data.index(b"\xFF\xD8\xFF\xE1"):])) as im:
                own = pillow(im.info["exif"].removeprefix(b"Exif\0\0"))
            same(own, s, (3000, 2000), where=name)
            said = f"{len(own.main)} + {len(own.exif)} + {len(own.gps)} tags as in its JPEG"
        print(f"  {name:32} EXIF {len(s.exif):3} GPS {len(s.gps):3} {said}")
        done += 1
    for path in glob.glob(os.path.join(FILES, "real.*.xmp")):
        if ".found." not in path:
            with open(path, "rb") as fh:
                properties(fh.read())
    print(f"{done} real files")


if __name__ == "__main__":
    cameras()
    packets()
    real()
