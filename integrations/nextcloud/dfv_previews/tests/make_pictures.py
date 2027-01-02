#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2027 Lilmill2000
# SPDX-License-Identifier: AGPL-3.0-or-later
"""The pictures for run.py: camera files as they are, and every other kind made from one of them.

    python make_pictures.py DFV_PROGRAM FOLDER_WITH_CAMERA_FILES OUT [MORE_FILES...]

Camera files under CC0 are at https://raw.pixls.us. MORE_FILES are taken as they are (a HEIC, for
instance, which dfv can't write).
"""
import shutil
import struct
import subprocess
import sys
import zlib
from pathlib import Path

CAMERA = {".cr2", ".cr3", ".nef", ".arw", ".raf", ".dng", ".orf", ".rw2", ".pef"}
MADE = "psd exr fits jxl avif jp2 hdr tga qoi dds sgi jxr tiff webp png gif bmp jpg".split()


def dicom(path, width=512, height=384):
    """A grey ramp in the plainest DICOM there is: explicit little-endian, 8 bits."""
    def part(group, element, kind, value):
        value += (b"\0" if kind in ("UI", "OB") else b" ") * (len(value) % 2)
        size = struct.pack("<HI", 0, len(value)) if kind in ("OB", "OW") else struct.pack("<H", len(value))
        return struct.pack("<HH", group, element) + kind.encode() + size + value

    def number(n):
        return struct.pack("<H", n)

    meta = part(2, 1, "OB", b"\0\1") + part(2, 2, "UI", b"1.2.840.10008.5.1.4.1.1.7") + part(2, 3, "UI", b"1.2.3.4") + part(2, 0x10, "UI", b"1.2.840.10008.1.2.1")
    pixels = bytes((x * 255 // width + y * 64 // height) & 255 for y in range(height) for x in range(width))
    body = b"".join([part(8, 0x16, "UI", b"1.2.840.10008.5.1.4.1.1.7"), part(8, 0x18, "UI", b"1.2.3.4"), part(0x28, 2, "US", number(1)),
                     part(0x28, 4, "CS", b"MONOCHROME2"), part(0x28, 0x10, "US", number(height)), part(0x28, 0x11, "US", number(width)),
                     part(0x28, 0x100, "US", number(8)), part(0x28, 0x101, "US", number(8)), part(0x28, 0x102, "US", number(7)),
                     part(0x28, 0x103, "US", number(0)), part(0x7FE0, 0x10, "OW", pixels)])
    path.write_bytes(bytes(128) + b"DICM" + part(2, 0, "UL", struct.pack("<I", len(meta))) + meta + body)


def see_through(path, width=600, height=400):
    """A PNG that fades from left to right."""
    rows = b"".join(b"\0" + b"".join(bytes((200, y * 255 // height, 40, x * 255 // width)) for x in range(width)) for y in range(height))
    chunks = [(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0)), (b"IDAT", zlib.compress(rows)), (b"IEND", b"")]
    path.write_bytes(b"\x89PNG\r\n\x1a\n" + b"".join(struct.pack(">I", len(d)) + t + d + struct.pack(">I", zlib.crc32(t + d)) for t, d in chunks))


def turned(path, jpeg):
    """The same JPEG with the note that it is to be turned to the right (EXIF orientation 6)."""
    exif = b"Exif\0\0MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0"
    path.write_bytes(jpeg[:2] + b"\xff\xe1" + struct.pack(">H", len(exif) + 2) + exif + jpeg[2:])


def main(dfv, camera, out, *more):
    out = Path(out)
    out.mkdir(parents=True, exist_ok=True)
    found = {}
    for file in sorted(Path(camera).iterdir()):
        if file.suffix.lower() in CAMERA:
            found.setdefault(file.suffix.lower(), file)
    for suffix, file in found.items():
        shutil.copyfile(file, out / f"camera{suffix}")
    first = max(found.values(), key=lambda file: file.stat().st_size)

    def convert(source, name, *options):
        subprocess.run([dfv, "convert", str(source), str(out / name), *options], check=True, stdout=subprocess.DEVNULL)

    for kind in MADE:
        convert(first, f"made.{kind}", "--size", "1800x1200")
    convert(first, "large.fits")  # not compressed, so 50 to 100 MB: for the memory that PHP takes
    dicom(out / "scan.dcm")
    see_through(out / "clear.png")
    convert(out / "clear.png", "clear.jxl")
    turned(out / "turned.jpg", (out / "made.jpg").read_bytes())
    (out / "broken.cr3").write_bytes(b"this is no picture at all " * 200)
    (out / "cut.nef").write_bytes(found[".nef"].read_bytes()[:2_000_000])
    for file in more:
        shutil.copyfile(file, out / f"more{Path(file).suffix.lower()}")
    for file in sorted(out.iterdir()):
        print(f"{file.stat().st_size:>12,}  {file.name}")


if __name__ == "__main__":
    main(*sys.argv[1:])
